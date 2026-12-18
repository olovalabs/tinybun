use crate::{Result, fail};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
};

struct Endpoint {
    tx: Sender<String>,
    rx: Receiver<String>,
    stop: Arc<AtomicBool>,
}
struct Parent {
    channel: Endpoint,
    id: u32,
    data: String,
}
thread_local! {
    static PARENT: RefCell<Option<Parent>> = const { RefCell::new(None) };
    static CHILDREN: RefCell<HashMap<u32, Endpoint>> = RefCell::default();
}
static NEXT: AtomicU32 = AtomicU32::new(1);

pub(super) fn is_worker() -> bool {
    PARENT.with_borrow(Option::is_some)
}
pub(super) fn stopped() -> bool {
    PARENT.with_borrow(|p| {
        p.as_ref()
            .is_some_and(|p| p.channel.stop.load(Ordering::Relaxed))
    })
}

fn start(data: &str) -> Result<u32> {
    let (entry, eval, data): (String, bool, String) = serde_json::from_str(data)?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (send, receive) = channel();
    let (reply, read) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let parent = Parent {
        channel: Endpoint {
            tx: reply.clone(),
            rx: receive,
            stop: stop.clone(),
        },
        id,
        data,
    };
    std::thread::Builder::new().name(format!("tb-worker-{id}")).stack_size(4*1024*1024).spawn(move||{
        PARENT.with_borrow_mut(|p| *p=Some(parent));
        let result=if eval {
            super::eval(&format!("const require=__tbModule.createRequire(process.cwd()+'/worker.cjs');\n{entry}"),false,&[])
        } else { super::module(&PathBuf::from(entry),&[]) };
        let code=match result {
            Ok(code)=>code,
            Err(e)=>{
                let _=reply.send(format!("error:{}",e));
                1
            }
        };
        let _=reply.send(format!("exit:{code}"));
    })?;
    CHILDREN.with_borrow_mut(|children| {
        children.insert(
            id,
            Endpoint {
                tx: send,
                rx: read,
                stop,
            },
        )
    });
    Ok(id)
}

pub(super) fn call(data: &str) -> Result<String> {
    let (op, id, payload): (&str, u32, String) = serde_json::from_str(data)?;
    if op == "init" {
        return PARENT.with_borrow(|p| match p {
            Some(parent) => Ok(serde_json::to_string(&(parent.id, &parent.data))?),
            None => Ok("[0,null]".into()),
        });
    }
    if op == "start" {
        return Ok(start(&payload)?.to_string());
    }
    let handle = |endpoint: &Endpoint| -> Result<String> {
        match op {
            "send" => {
                endpoint
                    .tx
                    .send(format!("message:{payload}"))
                    .map_err(|_| fail("closed worker channel"))?;
                Ok("true".into())
            }
            "poll" => match endpoint.rx.try_recv() {
                Ok(message) => Ok(message),
                Err(TryRecvError::Empty) => Ok("pending".into()),
                Err(TryRecvError::Disconnected) => Ok("exit:1".into()),
            },
            "stop" => {
                endpoint.stop.store(true, Ordering::Relaxed);
                Ok("true".into())
            }
            _ => Err(fail("unknown worker operation")),
        }
    };
    if id == 0 {
        return PARENT
            .with_borrow(|p| handle(&p.as_ref().ok_or_else(|| fail("not in worker"))?.channel));
    }
    CHILDREN.with_borrow_mut(|children| {
        let result = handle(children.get(&id).ok_or_else(|| fail("unknown worker"))?)?;
        if result.starts_with("exit:") {
            children.remove(&id);
        }
        Ok(result)
    })
}
