// Linux addon host. NativeScript supplies the engine-facing Node-API calls.
#include <unordered_map>
#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstring>
#include <deque>
#include <dlfcn.h>
#include <memory>
#include <string>
#include <vector>
#include "jsc-api.h"

namespace {
using Cleanup = void (*)(void*);
using Call = void (*)(napi_env, napi_value, void*, void*);
struct Function {
    napi_env env;
    napi_value callback;
    size_t limit, owners;
    void* data;
    napi_finalize finalize;
    void* context;
    Call call;
    std::mutex lock;
    std::condition_variable wake;
    std::deque<void*> queue;
    bool referenced = true, aborted = false;
};
struct Host {
    napi_env env;
    std::vector<std::pair<Cleanup, void*>> hooks;
    std::vector<std::shared_ptr<Function>> functions;
};
thread_local Host* host;
JSValueRef js(napi_value value) { return reinterpret_cast<JSValueRef>(value); }
JSValueRef error(JSContextRef ctx, JSValueRef* exception, const char* message) {
    auto text = JSStringCreateWithUTF8CString(message);
    auto value = JSValueMakeString(ctx, text);
    JSStringRelease(text);
    *exception = JSObjectMakeError(ctx, 1, &value, nullptr);
    return JSValueMakeUndefined(ctx);
}
napi_status buffer(napi_env env, napi_value array, size_t length, napi_value* result) {
    napi_value global, ctor, proto;
    auto status = napi_create_typedarray(env, napi_uint8_array, length, array, 0, result);
    if (status != napi_ok) return status;
    if (napi_get_global(env, &global) != napi_ok || napi_get_named_property(env, global, "Buffer", &ctor) != napi_ok ||
        napi_get_named_property(env, ctor, "prototype", &proto) != napi_ok) return napi_generic_failure;
    JSObjectSetPrototype(env->context, reinterpret_cast<JSObjectRef>(*result), js(proto));
    return napi_ok;
}
}
extern "C" {
napi_status napi_create_buffer(napi_env env, size_t size, void** data, napi_value* result) {
    napi_value array;
    void* bytes;
    auto status = napi_create_arraybuffer(env, size, &bytes, &array);
    if (status != napi_ok) return status;
    if (data) *data = bytes;
    return buffer(env, array, size, result);
}
napi_status napi_create_buffer_copy(napi_env env, size_t size, const void* src, void** data, napi_value* result) {
    void* bytes;
    auto status = napi_create_buffer(env, size, &bytes, result);
    if (status != napi_ok) return status;
    if (size) memcpy(bytes, src, size);
    if (data) *data = bytes;
    return napi_ok;
}
napi_status napi_create_external_buffer(napi_env env, size_t size, void* src, napi_finalize finalize, void* hint, napi_value* result) {
    napi_value array;
    auto status = napi_create_external_arraybuffer(env, src, size, finalize, hint, &array);
    return status == napi_ok ? buffer(env, array, size, result) : status;
}
napi_status napi_is_buffer(napi_env env, napi_value value, bool* result) {
    *result = JSValueGetTypedArrayType(env->context, js(value), nullptr) == kJSTypedArrayTypeUint8Array;
    return napi_ok;
}
napi_status napi_get_buffer_info(napi_env env, napi_value value, void** data, size_t* size) {
    return napi_get_typedarray_info(env, value, nullptr, size, data, nullptr, nullptr);
}
napi_status napi_fatal_exception(napi_env env, napi_value exception) {
    auto ctx = env->context;
    auto key = JSStringCreateWithUTF8CString("__tbReportError");
    auto global = JSContextGetGlobalObject(ctx);
    auto report = JSValueToObject(ctx, JSObjectGetProperty(ctx, global, key, nullptr), nullptr);
    JSStringRelease(key);
    JSValueRef arg = js(exception);
    JSObjectCallAsFunction(ctx, report, global, 1, &arg, &env->last_exception);
    return env->last_exception ? napi_pending_exception : napi_ok;
}
napi_status napi_add_env_cleanup_hook(napi_env env, Cleanup hook, void* data) {
    if (!host || host->env != env || !hook) return napi_invalid_arg;
    host->hooks.emplace_back(hook, data);
    return napi_ok;
}
napi_status napi_remove_env_cleanup_hook(napi_env env, Cleanup hook, void* data) {
    if (!host || host->env != env) return napi_invalid_arg;
    return std::erase(host->hooks, std::make_pair(hook, data)) ? napi_ok : napi_invalid_arg;
}
napi_status napi_create_threadsafe_function(napi_env env, napi_value callback, napi_value, napi_value,
    size_t limit, size_t owners, void* data, napi_finalize finalize, void* context, Call call, Function** out) {
    if (!host || host->env != env || !owners || !out || (!callback && !call)) return napi_invalid_arg;
    auto f = std::shared_ptr<Function>(new Function{env, callback, limit, owners, data, finalize, context, call});
    if (callback) JSValueProtect(env->context, js(callback));
    *out = f.get();
    host->functions.push_back(std::move(f));
    return napi_ok;
}
napi_status napi_call_threadsafe_function(Function* f, void* data, int blocking) {
    std::unique_lock lock(f->lock);
    while (f->limit && f->queue.size() >= f->limit && !f->aborted && f->owners) {
        if (!blocking) return napi_queue_full;
        if (std::this_thread::get_id() == f->env->thread_id) return napi_would_deadlock;
        f->wake.wait(lock);
    }
    if (f->aborted || !f->owners) return napi_closing;
    f->queue.push_back(data);
    return napi_ok;
}
napi_status napi_acquire_threadsafe_function(Function* f) {
    std::lock_guard lock(f->lock);
    if (f->aborted || !f->owners) return napi_closing;
    ++f->owners;
    return napi_ok;
}
napi_status napi_release_threadsafe_function(Function* f, int abort) {
    std::lock_guard lock(f->lock);
    if (!f->owners) return napi_invalid_arg;
    --f->owners;
    if (abort) f->aborted = true;
    f->wake.notify_all();
    return napi_ok;
}
napi_status napi_ref_threadsafe_function(napi_env, Function* f) { f->referenced = true; return napi_ok; }
napi_status napi_unref_threadsafe_function(napi_env, Function* f) { f->referenced = false; return napi_ok; }
napi_status napi_get_threadsafe_function_context(Function* f, void** out) { *out = f->context; return napi_ok; }

JSValueRef TBLoadAddon(JSContextRef ctx, const char* path, JSValueRef* exception) {
    // napi-rs resolves symbols through the process namespace. Promote only when requested.
    static const bool visible = [] {
        Dl_info info{};
        return dladdr(reinterpret_cast<void*>(&TBLoadAddon), &info) && dlopen(info.dli_fname, RTLD_NOLOAD | RTLD_NOW | RTLD_GLOBAL);
    }();
    if (!visible) return error(ctx, exception, "Cannot publish Node-API symbols");
    void* lib = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!lib) return error(ctx, exception, dlerror());
    auto init = reinterpret_cast<napi_value (*)(napi_env,napi_value)>(dlsym(lib, "napi_register_module_v1"));
    if (!init) { dlclose(lib); return error(ctx, exception, "Expected a Node-API addon"); }
    // Native finalizers may outlive module evaluation; keep the library mapped.
    if (!host) host = new Host{new napi_env__(JSContextGetGlobalContext(ctx))};
    auto env = host->env;
    napi_value exports;
    napi_create_object(env, &exports);
    auto value = init(env, exports);
    if (env->last_exception) {
        *exception = std::exchange(env->last_exception, nullptr);
        return JSValueMakeUndefined(ctx);
    }
    return js(value ? value : exports);
}
int TBPollAddons() {
    if (!host) return 0;
    bool pending = false;
    auto env = host->env;
    for (size_t i = 0; i < host->functions.size();) {
        auto f = host->functions[i];
        std::unique_lock lock(f->lock);
        for (int n = 0; n < 64 && !f->queue.empty(); ++n) {
            auto data = f->queue.front();
            f->queue.pop_front();
            bool aborted = f->aborted;
            f->wake.notify_one();
            lock.unlock();
            if (f->call) f->call(aborted ? nullptr : env, aborted ? nullptr : f->callback, f->context, data);
            else if (!aborted) {
                napi_value receiver;
                napi_get_undefined(env, &receiver);
                napi_call_function(env, receiver, f->callback, 0, nullptr, nullptr);
            }
            lock.lock();
        }
        if (!f->owners && f->queue.empty()) {
            lock.unlock();
            host->functions.erase(host->functions.begin() + i);
            if (f->finalize) f->finalize(env, f->data, f->context);
            if (f->callback) JSValueUnprotect(env->context, js(f->callback));
        } else {
            pending |= f->referenced || !f->queue.empty();
            ++i;
        }
    }
    return pending ? 2 : 1;
}
// Promise reactions can enqueue new work after the polling callback returns.
bool TBAddonPending() {
    if (!host) return false;
    for (const auto& f : host->functions) {
        std::lock_guard lock(f->lock);
        if (f->referenced || !f->queue.empty() || !f->owners) return true;
    }
    return false;
}
void TBReleaseAddons() {
    if (!host) return;
    while (!host->hooks.empty()) {
        auto [hook, data] = host->hooks.back();
        host->hooks.pop_back();
        hook(data);
    }
    for (auto& f : host->functions) {
        std::lock_guard lock(f->lock);
        f->aborted = true;
        f->wake.notify_all();
    }
    TBPollAddons();
    // Do not free state that unreferenced native threads may still hold.
    if (host->functions.empty()) {
        auto env = host->env;
        if (env->instance_data_finalize_cb) env->instance_data_finalize_cb(env, env->instance_data, env->instance_data_finalize_hint);
        delete env;
        delete host;
    }
    host = nullptr;
}
}
