//! Load libcurl only for registry requests. Keep one easy handle for connection reuse.
use std::ffi::{CStr, CString, c_char, c_long, c_void};
use std::ptr;

use curl_sys as curl;
use libloading::Library;

use crate::{Result, fail};

type Handle = *mut curl::CURL;
type Code = curl::CURLcode;

pub(super) struct Client {
    handle: Handle,
    headers: *mut curl::curl_slist,
    set: unsafe extern "C" fn(Handle, curl::CURLoption, ...) -> Code,
    info: unsafe extern "C" fn(Handle, curl::CURLINFO, ...) -> Code,
    perform: unsafe extern "C" fn(Handle) -> Code,
    error: unsafe extern "C" fn(Code) -> *const c_char,
    cleanup: unsafe extern "C" fn(Handle),
    free: unsafe extern "C" fn(*mut curl::curl_slist),
}

extern "C" fn receive(data: *mut c_char, size: usize, count: usize, user: *mut c_void) -> usize {
    let Some(len) = size.checked_mul(count) else {
        return 0;
    };
    // SAFETY: libcurl calls this synchronously with the request Vec and a buffer of len bytes.
    let body = unsafe { &mut *user.cast::<Vec<u8>>() };
    if len == 0 || len > 128 * 1024 * 1024 - body.len() {
        return 0;
    }
    body.extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast(), len) });
    len
}

impl Client {
    pub(super) fn new(accept: &CStr) -> Result<Self> {
        // SAFETY: signatures and option types follow libcurl's stable easy API.
        // Resolve every symbol before acquiring resources. The library outlives Drop.
        unsafe {
            // Initialize once before workers create easy handles. Do not unload
            // libcurl while its asynchronous resolver threads may still be alive.
            static LIBRARY: std::sync::LazyLock<Result<Library, String>> =
                std::sync::LazyLock::new(|| unsafe {
                    let lib = Library::new("libcurl.so.4").map_err(|e| e.to_string())?;
                    let global_init = lib
                        .get::<unsafe extern "C" fn(c_long) -> Code>(b"curl_global_init")
                        .map_err(|e| e.to_string())?;
                    if global_init(curl::CURL_GLOBAL_DEFAULT) != curl::CURLE_OK {
                        return Err("libcurl global initialization failed".into());
                    }
                    Ok(lib)
                });
            let lib = LIBRARY.as_ref().map_err(|e| fail(e.as_str()))?;
            let init = *lib.get::<unsafe extern "C" fn() -> Handle>(b"curl_easy_init")?;
            let append = *lib.get::<unsafe extern "C" fn(
                *mut curl::curl_slist,
                *const c_char,
            ) -> *mut curl::curl_slist>(b"curl_slist_append")?;
            let mut client = Self {
                set: *lib.get(b"curl_easy_setopt")?,
                info: *lib.get(b"curl_easy_getinfo")?,
                perform: *lib.get(b"curl_easy_perform")?,
                error: *lib.get(b"curl_easy_strerror")?,
                cleanup: *lib.get(b"curl_easy_cleanup")?,
                free: *lib.get(b"curl_slist_free_all")?,
                handle: init(),
                headers: ptr::null_mut(),
            };
            let h = client.handle;
            if h.is_null() {
                return Err(fail("libcurl initialization failed"));
            }
            client.headers = append(ptr::null_mut(), accept.as_ptr());
            if client.headers.is_null() {
                return Err(fail("libcurl header allocation failed"));
            }
            let set = client.set;
            client.check(set(h, curl::CURLOPT_NOSIGNAL, 1 as c_long))?;
            client.check(set(h, curl::CURLOPT_CONNECTTIMEOUT, 10 as c_long))?;
            client.check(set(h, curl::CURLOPT_TIMEOUT, 120 as c_long))?;
            client.check(set(h, curl::CURLOPT_FAILONERROR, 1 as c_long))?;
            client.check(set(h, curl::CURLOPT_HTTPHEADER, client.headers))?;
            client.check(set(h, curl::CURLOPT_ACCEPT_ENCODING, c"".as_ptr()))?;
            client.check(set(
                h,
                curl::CURLOPT_WRITEFUNCTION,
                receive as curl::curl_write_callback,
            ))?;
            Ok(client)
        }
    }

    fn check(&self, code: Code) -> Result<()> {
        if code == curl::CURLE_OK {
            return Ok(());
        }
        // SAFETY: curl_easy_strerror returns a static NUL-terminated string.
        let message = unsafe { CStr::from_ptr((self.error)(code)) };
        Err(fail(message.to_string_lossy()))
    }

    pub(super) fn get(&mut self, url: &str) -> Result<Vec<u8>> {
        let address = CString::new(url)?;
        let mut status: c_long = 0;
        let mut body = Vec::<u8>::new();
        let data = ptr::from_mut(&mut body).cast::<c_void>();
        // SAFETY: URL is copied by libcurl, status is a long, and no other code
        // accesses the callback buffer until the synchronous request returns.
        unsafe {
            self.check((self.set)(self.handle, curl::CURLOPT_URL, address.as_ptr()))?;
            self.check((self.set)(self.handle, curl::CURLOPT_WRITEDATA, data))?;
            let code = (self.perform)(self.handle);
            self.check((self.set)(
                self.handle,
                curl::CURLOPT_WRITEDATA,
                ptr::null_mut::<c_void>(),
            ))?;
            self.check(code)
                .map_err(|e| fail(format!("GET {url}: {e}")))?;
            self.check((self.info)(
                self.handle,
                curl::CURLINFO_RESPONSE_CODE,
                &mut status as *mut c_long,
            ))?;
        }
        if status != 200 {
            return Err(fail(format!("GET {url}: HTTP {status}")));
        }
        Ok(body)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: these are the resources owned by this handle, never shared.
        unsafe {
            if !self.handle.is_null() {
                (self.cleanup)(self.handle);
            }
            (self.free)(self.headers);
        }
    }
}
