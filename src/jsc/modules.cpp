// This bridge is compiled against the same Bun WebKit revision as libJavaScriptCore.
// Rust owns filesystem access and package resolution. WebKit parses, links and
// evaluates the module graph, including cycles and dynamic import().
#include <cmakeconfig.h>
#include <JavaScriptCore/JavaScript.h>
#include <JavaScriptCore/APICast.h>
#include <JavaScriptCore/JSCInlines.h>
#include <JavaScriptCore/ObjectConstructor.h>
#include <JavaScriptCore/GlobalObjectMethodTable.h>
#include <JavaScriptCore/JSModuleLoaderInlines.h>
#include <JavaScriptCore/JSSourceCode.h>
#include <JavaScriptCore/JSPromise.h>
#include <JavaScriptCore/JSLock.h>
#include <JavaScriptCore/DeferredWorkTimer.h>
#include <JavaScriptCore/ScriptFetcher.h>
#include <wtf/text/CString.h>

namespace {
using namespace JSC;
using namespace WTF;
using ModuleCallback = const char* (*)(const char*, const char*, size_t*, bool*);
thread_local ModuleCallback load;

String read(const String& name, const String* parent, bool& failed)
{
    auto key = name.utf8();
    auto base = parent ? parent->utf8() : UTF8CString();
    size_t size = 0;
    auto* bytes = load(reinterpret_cast<const char*>(key.data()), parent ? reinterpret_cast<const char*>(base.data()) : nullptr, &size, &failed);
    return String::fromUTF8(std::span<const char>(bytes, size));
}

Identifier resolve(JSGlobalObject* global, JSModuleLoader*, JSValue key, JSValue parent, RefPtr<ScriptFetcher>, bool)
{
    auto& vm = global->vm();
    auto scope = DECLARE_THROW_SCOPE(vm);
    auto id = key.toPropertyKey(global);
    RETURN_IF_EXCEPTION(scope, {});
    if (id.isSymbol()) return id;
    auto base = parent.isString() ? parent.toWTFString(global) : emptyString();
    RETURN_IF_EXCEPTION(scope, {});
    bool failed = false;
    auto result = read(id.string(), &base, failed);
    if (failed) {
        throwTypeError(global, scope, result);
        return {};
    }
    return Identifier::fromString(vm, result);
}

JSPromise* fetch(JSGlobalObject* global, JSModuleLoader*, JSValue key, const String&, RefPtr<ScriptFetchParameters>, RefPtr<ScriptFetcher>)
{
    auto& vm = global->vm();
    auto scope = DECLARE_THROW_SCOPE(vm);
    auto name = key.toWTFString(global);
    RETURN_IF_EXCEPTION(scope, JSPromise::rejectedPromiseWithCaughtException(global, scope));
    bool failed = false;
    auto text = read(name, nullptr, failed);
    scope.release();
    if (failed) return JSPromise::rejectedPromise(global, createError(global, text));
    auto source = makeSource(text, SourceOrigin {URL({}, name)}, SourceTaintedOrigin::Untainted, name, TextPosition(), SourceProviderSourceType::Module);
    return JSPromise::resolvedPromise(global, JSSourceCode::create(vm, WTF::move(source)));
}

JSPromise* dynamicImport(JSGlobalObject* global, JSModuleLoader* loader, JSString* name, RefPtr<ScriptFetchParameters> params, const SourceOrigin& origin, bool deferred)
{
    auto& vm = global->vm();
    auto scope = DECLARE_THROW_SCOPE(vm);
    auto value = name->value(global);
    RETURN_IF_EXCEPTION(scope, JSPromise::rejectedPromiseWithCaughtException(global, scope));
    auto base = Identifier::fromString(vm, origin.url().string());
    scope.release();
    return loader->requestImportModule(global, Identifier::fromString(vm, value), base, WTF::move(params), nullptr, deferred, loader->asyncEvaluationOrderForKey(base));
}

JSObject* meta(JSGlobalObject* global, JSModuleLoader*, JSValue key, JSModuleRecord*, RefPtr<ScriptFetcher>)
{
    auto& vm = global->vm();
    auto* obj = constructEmptyObject(vm, global->nullPrototypeObjectStructure());
    obj->putDirect(vm, Identifier::fromString(vm, "url"_s), key);
    URL url({}, key.toWTFString(global));
    if (url.protocolIsFile()) {
        auto path = url.fileSystemPath();
        obj->putDirect(vm, Identifier::fromString(vm, "filename"_s), jsString(vm, path));
        obj->putDirect(vm, Identifier::fromString(vm, "dirname"_s), jsString(vm, path.left(path.reverseFind('/'))));
    }
    return obj;
}
}

extern "C" __attribute__((visibility("default"))) bool TBDrainTasks(JSContextRef ctx)
{
    auto* global = toJS(ctx);
    JSC::JSLockHolder lock(global);
    auto& vm = global->vm();
    auto& timer = vm.deferredWorkTimer.get();
    if (timer.hasAnyPendingWork())
        timer.doWork(vm);
    return timer.hasImminentlyScheduledWork();
}

extern "C" __attribute__((visibility("default"))) void TBHeapStats(JSContextRef ctx, size_t* out)
{
    auto* global = toJS(ctx);
    JSC::JSLockHolder lock(global);
    auto& heap = global->vm().heap;
    out[0] = heap.capacity();
    out[1] = heap.size();
    out[2] = heap.extraMemorySize();
}

extern "C" __attribute__((visibility("default"))) void TBInstallModules(JSGlobalContextRef ctx, ModuleCallback callback)
{
    auto* global = toJS(ctx);
    JSC::JSLockHolder lock(global);
    static const auto table = [global] {
        auto hooks = *global->globalObjectMethodTable();
        hooks.moduleLoaderResolve = resolve;
        hooks.moduleLoaderFetch = fetch;
        hooks.moduleLoaderImportModule = dynamicImport;
        hooks.moduleLoaderCreateImportMetaProperties = meta;
        return hooks;
    }();
    load = callback;
    global->m_globalObjectMethodTable = &table;
}
