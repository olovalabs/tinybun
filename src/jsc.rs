//! Optional in-process JavaScriptCore. The installer never loads the engine.
mod modules;
mod node;
mod node_extra;
mod server;
mod workers;
use crate::{Result, fail};
use libloading::Library;
use std::{
    env,
    ffi::{OsString, c_void},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::OnceLock,
};

// Opaque pointers from JavaScriptCore's JSBase.h, JSObjectRef.h and JSStringRef.h.
type Ref = *mut c_void;
type Callback = unsafe extern "C" fn(Ref, Ref, Ref, usize, *const Ref, *mut Ref) -> Ref;
macro_rules! bindings {
    ($($name:ident($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        #[allow(non_snake_case)]
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
            _library: Library,
        }
        impl Api {
            fn load(path: &Path) -> Result<Self> {
                // SAFETY: only load the installed engine or a user-selected library.
                // The handle lives for the process, including JSC background threads.
                unsafe {
                    let lib = Library::new(path)?;
                    Ok(Self { $($name: *lib.get(stringify!($name).as_bytes())?,)+ _library: lib })
                }
            }
        }
    }
}
bindings! {
    JSContextGroupCreate() -> Ref;
    JSContextGroupRelease(Ref);
    JSGlobalContextCreateInGroup(Ref, Ref) -> Ref;
    JSGlobalContextRelease(Ref);
    JSContextGetGlobalObject(Ref) -> Ref;
    JSEvaluateScript(Ref, Ref, Ref, Ref, i32, *mut Ref) -> Ref;
    JSStringCreateWithCharacters(*const u16, usize) -> Ref;
    JSStringRelease(Ref);
    JSStringGetMaximumUTF8CStringSize(Ref) -> usize;
    JSStringGetUTF8CString(Ref, *mut u8, usize) -> usize;
    JSValueToStringCopy(Ref, Ref, *mut Ref) -> Ref;
    JSValueMakeUndefined(Ref) -> Ref;
    JSValueMakeString(Ref, Ref) -> Ref;
    JSObjectMakeFunctionWithCallback(Ref, Ref, Callback) -> Ref;
    JSObjectSetProperty(Ref, Ref, Ref, Ref, u32, *mut Ref);
}

static ENGINE: OnceLock<Result<Api, String>> = OnceLock::new();

pub fn library() -> Option<PathBuf> {
    if let Some(path) = env::var_os("TB_JSC_LIBRARY") {
        return Some(path.into());
    }
    let name = libloading::library_filename("tb-jsc");
    let installed = env::home_dir()?.join(".local/lib/tinybun").join(name);
    installed.is_file().then_some(installed)
}

struct Context<'a> {
    api: &'a Api,
    group: Ref,
    ctx: Ref,
}
impl Drop for Context<'_> {
    fn drop(&mut self) {
        // SAFETY: the sole owner of this global context, on its creating thread.
        // Bun WebKit takes the VM lock for group teardown, not context release.
        // Keep the group alive until the context has been unprotected.
        unsafe {
            if let Ok(release) = self
                .api
                ._library
                .get::<unsafe extern "C" fn()>(b"TBReleaseAddons")
            {
                release();
            }
            (self.api.JSGlobalContextRelease)(self.ctx);
            (self.api.JSContextGroupRelease)(self.group);
        }
    }
}

impl Api {
    fn string(&self, value: &str) -> Ref {
        let chars: Vec<_> = value.encode_utf16().collect();
        // SAFETY: JSC copies the UTF-16 buffer, including any embedded NULs.
        unsafe { (self.JSStringCreateWithCharacters)(chars.as_ptr(), chars.len()) }
    }

    unsafe fn text(&self, ctx: Ref, value: Ref, exception: *mut Ref) -> Option<Vec<u8>> {
        // SAFETY: value belongs to ctx. The copy is owned until JSStringRelease.
        unsafe {
            let text = (self.JSValueToStringCopy)(ctx, value, exception);
            if text.is_null() {
                return None;
            }
            let size = (self.JSStringGetMaximumUTF8CStringSize)(text);
            let mut bytes = Vec::with_capacity(size);
            let n = (self.JSStringGetUTF8CString)(text, bytes.as_mut_ptr(), size);
            (self.JSStringRelease)(text);
            bytes.set_len(n.saturating_sub(1));
            Some(bytes)
        }
    }
}

unsafe extern "C" fn print<const ERR: bool>(
    ctx: Ref,
    _: Ref,
    _: Ref,
    count: usize,
    args: *const Ref,
    exception: *mut Ref,
) -> Ref {
    let api = ENGINE.get().unwrap().as_ref().unwrap();
    let mut line = Vec::new();
    // SAFETY: JSC passes count live arguments; args can be null for zero arguments.
    unsafe {
        for i in 0..count {
            if i != 0 {
                line.push(b' ');
            }
            let Some(bytes) = api.text(ctx, *args.add(i), exception) else {
                return (api.JSValueMakeUndefined)(ctx);
            };
            line.extend_from_slice(&bytes);
        }
        line.push(b'\n');
        if ERR {
            let _ = io::stderr().write_all(&line);
        } else {
            let _ = io::stdout().write_all(&line);
        }
        (api.JSValueMakeUndefined)(ctx)
    }
}

impl Context<'_> {
    fn evaluate(&self, source: &str, filename: &str) -> Result<()> {
        let api = self.api;
        let script = api.string(source);
        let url = api.string(filename);
        let mut exception = null_mut();
        // SAFETY: script and URL are retained through synchronous evaluation;
        // null thisObject selects the global object.
        unsafe {
            (api.JSEvaluateScript)(self.ctx, script, null_mut(), url, 1, &mut exception);
            (api.JSStringRelease)(script);
            (api.JSStringRelease)(url);
            if !exception.is_null() {
                let text = api
                    .text(self.ctx, exception, null_mut())
                    .unwrap_or_else(|| b"JavaScript exception".to_vec());
                return Err(fail(format!(
                    "{filename}: {}",
                    String::from_utf8_lossy(&text)
                )));
            }
        }
        Ok(())
    }
}

pub fn module(file: &Path, args: &[OsString]) -> Result<u8> {
    let library = library().ok_or_else(|| fail("ES modules require the TinyBun JSC library"))?;
    let file = std::path::absolute(file)?;
    let url = serde_json::to_string(&modules::file_url(&file)?)?;
    let script = format!(
        "import({url}).then(()=>globalThis.__tbLoaded=true, e=>{{__tbReportError(e);globalThis.__tbLoaded=true}})"
    );
    execute(&library, &file, &script, args, true)
}

pub fn run(library: &Path, file: &Path, args: &[OsString]) -> Result<u8> {
    let source = fs::read_to_string(file).map_err(|e| fail(format!("{}: {e}", file.display())))?;
    execute(library, file, &source, args, false)
}

pub fn eval(source: &str, print_result: bool, args: &[OsString]) -> Result<u8> {
    let engine = library().ok_or_else(|| fail("install the JSC library or set TB_JSC_LIBRARY"))?;
    let expression;
    let source = if print_result {
        expression = format!("console.log(({source}\n))");
        &expression
    } else {
        source
    };
    execute(&engine, Path::new("[eval]"), source, args, false)
}

fn execute(
    library: &Path,
    file: &Path,
    source: &str,
    args: &[OsString],
    module: bool,
) -> Result<u8> {
    let api = ENGINE
        .get_or_init(|| {
            Api::load(library).map_err(|e| format!("cannot load {}: {e}", library.display()))
        })
        .as_ref()
        .map_err(|e| fail(e.as_str()))?;
    // SAFETY: JSC creates the context and owns all registered functions.
    let context = unsafe {
        let group = (api.JSContextGroupCreate)();
        if group.is_null() {
            return Err(fail("JavaScriptCore VM creation failed"));
        }
        let ctx = (api.JSGlobalContextCreateInGroup)(group, null_mut());
        if ctx.is_null() {
            (api.JSContextGroupRelease)(group);
            return Err(fail("JavaScriptCore context creation failed"));
        }
        let context = Context { api, group, ctx };
        if let Ok(install) = api
            ._library
            .get::<unsafe extern "C" fn(Ref, modules::Callback)>(b"TBInstallModules")
        {
            install(ctx, modules::load);
        } else if module {
            return Err(fail(
                "JSC library lacks the TinyBun module loader; rebuild it with scripts/build-jsc-linux.sh",
            ));
        }
        let global = (api.JSContextGetGlobalObject)(ctx);
        for (name, callback) in [
            ("print", print::<false> as Callback),
            ("printErr", print::<true> as Callback),
            ("__tbHost", server::host as Callback),
        ] {
            let key = api.string(name);
            let func = (api.JSObjectMakeFunctionWithCallback)(ctx, key, callback);
            (api.JSObjectSetProperty)(ctx, global, key, func, 0, null_mut());
            (api.JSStringRelease)(key);
        }
        context
    };
    let exe = env::current_exe()?;
    let argv = serde_json::to_string(
        &[exe.as_os_str(), file.as_os_str()]
            .into_iter()
            .chain(args.iter().map(OsString::as_os_str))
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>(),
    )?;
    context.evaluate(&format!("globalThis.console={{log:print,info:print,warn:printErr,error:printErr}};globalThis.process={{argv:{argv},pid:{}}};globalThis.arguments=process.argv.slice(2);", std::process::id()), "tb:bootstrap")?;
    context.evaluate(include_str!("jsc/node.js"), "tb:node")?;
    context.evaluate(include_str!("jsc/node_extra.js"), "tb:node-extra")?;
    context.evaluate(include_str!("jsc/workers.js"), "tb:workers")?;
    context.evaluate(include_str!("jsc/compat.js"), "tb:compat")?;
    context.evaluate(include_str!("jsc/modules.js"), "tb:modules")?;
    context.evaluate(include_str!("jsc/runtime.js"), "tb:runtime")?;
    // SAFETY: retain the handler inside the VM for the lifetime of the context.
    unsafe {
        if let Ok(set) = api
            ._library
            .get::<unsafe extern "C" fn(Ref, Ref, *mut Ref)>(
                b"JSGlobalContextSetUnhandledRejectionCallback",
            )
        {
            let script = api.string("(promise,error)=>__tbReportError(error)");
            let callback =
                (api.JSEvaluateScript)(context.ctx, script, null_mut(), null_mut(), 1, null_mut());
            (api.JSStringRelease)(script);
            if !callback.is_null() {
                set(context.ctx, callback, null_mut());
            }
        }
    }
    context.evaluate(source, &file.to_string_lossy())?;
    server::run(&context)?;
    if module {
        context.evaluate(
            "if (!globalThis.__tbLoaded) throw Error('Unsettled module evaluation')",
            "tb:modules",
        )?;
    }
    Ok(node::exit_code())
}
