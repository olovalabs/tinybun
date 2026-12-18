use crate::{Result, fail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{from_str, to_string, value::RawValue};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread,
    time::Duration,
};

pub(super) fn builtin(name: &str) -> Option<&'static str> {
    macro_rules! module {
        ($name:literal, $exports:literal) => {
            concat!(
                "const mod = globalThis.__tbBuiltins.",
                $name,
                "; export default mod; export const {",
                $exports,
                "} = mod;"
            )
        };
    }
    Some(match name {
        "util" => module!(
            "util",
            "styleText,stripVTControlCharacters,inspect,format,formatWithOptions,isDeepStrictEqual,parseEnv,promisify,TextEncoder,TextDecoder"
        ),
        "events" => module!(
            "events",
            "EventEmitter,once,getEventListeners,listenerCount"
        ),
        "child_process" => module!(
            "child_process",
            "spawnSync,spawn,exec,execSync,execFile,execFileSync,ChildProcess"
        ),
        "readline" => module!(
            "readline",
            "Interface,createInterface,emitKeypressEvents,cursorTo,moveCursor,clearLine,clearScreenDown"
        ),
        _ => return None,
    })
}

#[derive(Deserialize)]
struct Spawn {
    file: String,
    args: Vec<String>,
    cwd: Option<String>,
    env: HashMap<String, String>,
    stdio: [String; 3],
    detached: bool,
}

fn stdio(mode: &str) -> Result<Stdio> {
    match mode {
        "pipe" => Ok(Stdio::piped()),
        "inherit" => Ok(Stdio::inherit()),
        "ignore" => Ok(Stdio::null()),
        _ => Err(fail(format!("unsupported stdio mode {mode}"))),
    }
}

// Drain both pipes concurrently, even for spawnSync. A bounded queue keeps an
// active child from consuming unbounded memory while JavaScript is busy.
type Output = (u8, io::Result<String>);
fn drain(mut pipe: impl Read + Send + 'static, fd: u8, tx: SyncSender<Output>) {
    thread::spawn(move || {
        let mut bytes = [0; 16384];
        loop {
            let result = match pipe.read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other,
            };
            let done = !matches!(result, Ok(n) if n > 0);
            let data = result.map(|n| STANDARD.encode(&bytes[..n]));
            if tx.send((fd, data)).is_err() || done {
                break;
            }
        }
    });
}

struct Process {
    child: Child,
    input: Option<Sender<Vec<u8>>>,
    output: Receiver<Output>,
}
thread_local! { static CHILDREN: RefCell<HashMap<u32, Process>> = RefCell::default(); }

fn spawn(opts: Spawn) -> Result<String> {
    let mut cmd = Command::new(opts.file);
    cmd.args(opts.args)
        .env_clear()
        .envs(opts.env)
        .stdin(stdio(&opts.stdio[0])?)
        .stdout(stdio(&opts.stdio[1])?)
        .stderr(stdio(&opts.stdio[2])?);
    if let Some(dir) = opts.cwd {
        cmd.current_dir(dir);
    }
    if opts.detached {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid is async-signal-safe; no allocation before exec.
            unsafe {
                cmd.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        }
    }
    let mut child = cmd.spawn().map_err(|e| {
        let code = match e.kind() {
            io::ErrorKind::NotFound => "ENOENT",
            io::ErrorKind::PermissionDenied => "EACCES",
            io::ErrorKind::InvalidInput => "EINVAL",
            _ => "EIO",
        };
        fail(format!("{code}: {e}"))
    })?;
    let pid = child.id();
    let (tx, output) = mpsc::sync_channel(16);
    if let Some(pipe) = child.stdout.take() {
        drain(pipe, 1, tx.clone());
    }
    if let Some(pipe) = child.stderr.take() {
        drain(pipe, 2, tx);
    }
    CHILDREN.with_borrow_mut(|children| {
        children.insert(
            pid,
            Process {
                child,
                input: None,
                output,
            },
        );
    });
    Ok(pid.to_string())
}

impl Process {
    fn write(&mut self, data: Option<&str>) -> Result<()> {
        let Some(data) = data else {
            self.child.stdin.take();
            self.input.take();
            return Ok(());
        };
        if let Some(mut input) = self.child.stdin.take() {
            let (tx, rx) = mpsc::channel::<Vec<u8>>();
            thread::spawn(move || {
                for bytes in rx {
                    if input.write_all(&bytes).is_err() {
                        break;
                    }
                }
            });
            self.input = Some(tx);
        }
        self.input
            .as_ref()
            .ok_or_else(|| fail("stdin closed"))?
            .send(STANDARD.decode(data)?)?;
        Ok(())
    }

    // A synchronous caller without a deadline can block until the next pipe
    // event or exit. Async callers must return immediately to the JSC loop.
    fn next(&mut self, timeout: Option<Duration>) -> Result<(String, bool)> {
        use mpsc::RecvTimeoutError::{Disconnected, Timeout};
        let received = match timeout {
            None => self.output.recv().map_err(|_| Disconnected),
            Some(interval) => self.output.recv_timeout(interval),
        };
        match received {
            Ok((fd, chunk)) => return Ok((to_string(&(fd, chunk?))?, false)),
            Err(Timeout) => return Ok(("null".into(), false)),
            Err(Disconnected) => {}
        }
        let status = if let Some(interval) = timeout {
            let Some(status) = self.child.try_wait()? else {
                if !interval.is_zero() {
                    thread::sleep(interval);
                }
                return Ok(("null".into(), false));
            };
            status
        } else {
            self.child.wait()?
        };
        Ok((to_string(&(0, status.code(), signal_name(status)))?, true))
    }
}

#[cfg(unix)]
const SIGNALS: &[(&str, rustix::process::Signal)] = {
    use rustix::process::Signal;
    &[
        ("SIGTERM", Signal::TERM),
        ("SIGKILL", Signal::KILL),
        ("SIGINT", Signal::INT),
        ("SIGHUP", Signal::HUP),
        ("SIGQUIT", Signal::QUIT),
        ("SIGPIPE", Signal::PIPE),
        ("SIGABRT", Signal::ABORT),
        ("SIGSEGV", Signal::SEGV),
        ("SIGALRM", Signal::ALARM),
        ("SIGUSR1", Signal::USR1),
        ("SIGUSR2", Signal::USR2),
        ("SIGSTOP", Signal::STOP),
        ("SIGCONT", Signal::CONT),
        ("SIGTSTP", Signal::TSTP),
        ("SIGWINCH", Signal::WINCH),
    ]
};

fn signal_name(status: ExitStatus) -> Option<&'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let number = status.signal()?;
        SIGNALS
            .iter()
            .find(|(_, sig)| sig.as_raw() == number)
            .map(|(name, _)| *name)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

fn kill(child: &mut Child, name: &str) -> Result<()> {
    #[cfg(unix)]
    {
        let (_, signal) = SIGNALS
            .iter()
            .find(|(key, _)| *key == name)
            .ok_or_else(|| fail(format!("unknown signal {name}")))?;
        rustix::process::kill_process(rustix::process::Pid::from_child(child), *signal)?;
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        child.kill()?;
    }
    Ok(())
}

#[cfg(unix)]
mod terminal {
    use super::*;
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr},
    };

    struct Cooked(Termios);
    impl Drop for Cooked {
        fn drop(&mut self) {
            let _ = tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
        }
    }
    thread_local! { static SAVED: RefCell<Option<Cooked>> = const { RefCell::new(None) }; }

    pub(super) fn raw(enable: bool) -> Result<String> {
        SAVED.with_borrow_mut(|saved| {
            if !enable {
                saved.take();
            } else if saved.is_none() {
                let original = tcgetattr(io::stdin())?;
                let mut raw = original.clone();
                raw.make_raw();
                // Keep output processing: stdin and stdout can be the same tty.
                raw.output_modes = original.output_modes;
                tcsetattr(io::stdin(), OptionalActions::Now, &raw)?;
                *saved = Some(Cooked(original));
            }
            Ok("null".into())
        })
    }

    pub(super) fn size(fd: u8) -> Result<String> {
        let size = if fd == 2 {
            tcgetwinsize(io::stderr())?
        } else {
            tcgetwinsize(io::stdout())?
        };
        Ok(to_string(&(size.ws_col, size.ws_row))?)
    }

    pub(super) fn input() -> Result<String> {
        let stdin = io::stdin();
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        if poll(&mut fds, Some(&Timespec::default()))? == 0 {
            return Ok("null".into());
        }
        let mut bytes = [0; 4096];
        let n = rustix::io::read(stdin, &mut bytes[..])?;
        Ok(to_string(&STANDARD.encode(&bytes[..n]))?)
    }
}

pub(super) fn call(data: &str) -> Result<String> {
    let (op, args): (&str, &RawValue) = from_str(data)?;
    match op {
        #[cfg(unix)]
        "signal" => {
            use rustix::process::{Pid, kill_process, test_kill_process};
            let (pid, signal): (i32, &str) = from_str(args.get())?;
            let pid = Pid::from_raw(pid)
                .filter(|_| pid > 0)
                .ok_or_else(|| fail("EINVAL: expected a positive pid"))?;
            let result = if signal == "0" {
                test_kill_process(pid)
            } else {
                let (_, sig) = SIGNALS
                    .iter()
                    .find(|(name, _)| *name == signal)
                    .ok_or_else(|| fail("EINVAL: invalid signal"))?;
                kill_process(pid, *sig)
            };
            result.map_err(|err| match err {
                rustix::io::Errno::SRCH => fail("ESRCH: no such process"),
                rustix::io::Errno::PERM => fail("EPERM: operation not permitted"),
                _ => fail(err.to_string()),
            })?;
            Ok("true".into())
        }
        "spawn" => spawn(from_str(args.get())?),
        "poll" => CHILDREN.with_borrow_mut(|children| {
            let (pid, timeout): (u32, Option<u64>) = from_str(args.get())?;
            let proc = children
                .get_mut(&pid)
                .ok_or_else(|| fail("unknown child"))?;
            let (event, finished) = proc.next(timeout.map(Duration::from_millis))?;
            if finished {
                children.remove(&pid);
            }
            Ok(event)
        }),
        "write" => CHILDREN.with_borrow_mut(|children| {
            let (pid, chunk): (u32, Option<&str>) = from_str(args.get())?;
            let proc = children
                .get_mut(&pid)
                .ok_or_else(|| fail("unknown child"))?;
            proc.write(chunk)?;
            Ok("null".into())
        }),
        "kill" => CHILDREN.with_borrow_mut(|children| {
            let (pid, signal): (u32, &str) = from_str(args.get())?;
            let proc = children
                .get_mut(&pid)
                .ok_or_else(|| fail("unknown child"))?;
            kill(&mut proc.child, signal)?;
            Ok("true".into())
        }),
        #[cfg(unix)]
        "raw" => terminal::raw(from_str(args.get())?),
        #[cfg(unix)]
        "size" => terminal::size(from_str(args.get())?),
        #[cfg(unix)]
        "input" => terminal::input(),
        #[cfg(not(unix))]
        "input" => {
            let mut bytes = [0; 4096];
            let n = io::stdin().read(&mut bytes)?;
            Ok(to_string(&STANDARD.encode(&bytes[..n]))?)
        }
        _ => Err(fail(format!("unsupported runtime operation: {op}"))),
    }
}
