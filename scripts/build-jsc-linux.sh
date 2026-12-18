#!/usr/bin/env bash
# Build the optional in-process runtime from the Bun WebKit Linux x64 LTO SDK.
set -euo pipefail
cd "$(dirname "$0")/.."
base="$PWD/.tools/javascriptcore"
sdk="$base/bun-webkit"
rev=d6375c72affe0f70222cdcb45012b10f0bf3a9d5
out=${1:-"$HOME/.local/lib/tinybun"}
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Requires Linux x86_64' >&2; exit 1; }
if [[ ! -d "$sdk" ]]; then
  mkdir -p "$base"
  archive=$(mktemp "$base/webkit.XXXXXXXX")
  trap 'rm -f "$archive"' EXIT
  curl -fsSL --retry 3 "https://github.com/oven-sh/WebKit/releases/download/autobuild-$rev/bun-webkit-linux-amd64-lto.tar.gz" -o "$archive"
  echo "f6d7bfd584b76a85f5febee91a09597bf90861c5a8fef78a5dd83877e3089fe9  $archive" | sha256sum -c -
  tar xzf "$archive" -C "$base"
  rm -f "$archive"
  trap - EXIT
fi
[[ $(jq -r .version "$sdk/package.json") == "0.0.1-$rev" ]] || { echo "Expected bun-webkit-linux-amd64-lto 0.0.1-$rev in $sdk" >&2; exit 1; }
# The SDK was built with USE_EXTERNAL_MIMALLOC. Fetch its vendored sources.
export source_url="https://raw.githubusercontent.com/oven-sh/WebKit/$rev/Source/bmalloc/mimalloc/mimalloc"
export mi="$base/mimalloc-$rev"
mkdir -p "$mi" "$out"
if [[ ! -e "$mi/.complete" ]]; then
  for tree in include:e03f5a1be2139998da28761347f29d34f5a6b170 src:502d503c1da37ca7e204a04c1363901e93107e4f; do
    curl -fsSL "https://api.github.com/repos/oven-sh/WebKit/git/trees/${tree#*:}?recursive=1" |
      jq -r --arg dir "${tree%:*}" '.tree[] | select(.type=="blob" and (.path|test("\\.[ch]$"))) | [$dir+"/"+.path, .sha] | @tsv' |
      xargs -P 6 -n 2 bash -ec '
        file="$mi/$1"
        mkdir -p "$(dirname "$file")"
        if [[ ! -f $file || $(git hash-object "$file") != "$2" ]]; then
          curl -fsSL --retry 2 "$source_url/$1" -o "$file"
          [[ $(git hash-object "$file") == "$2" ]]
        fi' _
  done
  curl -fsSL "$source_url/LICENSE" -o "$mi/LICENSE"
  touch "$mi/.complete"
fi
build="$PWD/target/jsc"
mkdir -p "$build"
# bmalloc requests thread-local collection on idle. This hook is provided by
# the embedder, not the standalone mimalloc archive.
clang -O2 -fPIC -DMI_BUILD_RELEASE -DNDEBUG -I"$mi/include" -I"$mi/src" -c -x c - -o "$build/mi.o" <<'C'
#include "static.c"
void mi_on_thread_idle(void) { mi_collect(false); }
C
clang++ -std=c++23 -O2 -fPIC -fno-exceptions -fno-rtti -DNDEBUG -DBUILDING_JSCONLY__ \
  -DBUILDING_WITH_CMAKE -DHAVE_CONFIG_H -DSTATICALLY_LINKED_WITH_JavaScriptCore \
  -DSTATICALLY_LINKED_WITH_WTF -DSTATICALLY_LINKED_WITH_bmalloc -DPAS_BMALLOC=1 \
  -isystem "$sdk/include" -isystem "$sdk/include/JavaScriptCore" -isystem "$mi/include" \
  -c src/jsc/modules.cpp -o "$build/modules.o"
# NativeScript's JSCore Node-API adapter uses the same weak-handle API on
# Android as the standalone Linux SDK. Select it without changing target OS.
ns_rev=b8bff1396153305aa2de9ff10476912f0706e03d
ns="$base/nativescript-$ns_rev"
if [[ ! -f "$ns/.complete" ]]; then
  mkdir -p "$ns/jsc" "$ns/common"
  url="https://raw.githubusercontent.com/NativeScript/runtimes/$ns_rev"
  for file in jsc-api.cpp jsc-api.h; do
    curl --retry 2 -fsSL "$url/vendor/jsc/$file" -o "$ns/jsc/$file"
  done
  for file in js_native_api.h js_native_api_types.h jsc_type_tag.h; do
    curl --retry 2 -fsSL "$url/NativeScript/napi/common/$file" -o "$ns/common/$file"
  done
  curl --retry 2 -fsSL "$url/packages/android-jsc/LICENSE" -o "$ns/LICENSE"
  touch "$ns/.complete"
fi
# A Node-API constructor returning no object uses its implicit receiver.
# napi-rs does this for instances initialized by Rust factories.
sed -e 's/__ANDROID__/__linux__/g' \
    -e '/return ToJSObject(info->_env, result);/i\    if (!result || !JSValueIsObject(ctx, ToJSValue(result))) return instance;' \
    "$ns/jsc/jsc-api.cpp" > "$build/jsc-api.cpp"
napi_flags=(-std=c++23 -fPIC -O2 -DNDEBUG -include unordered_map -include utility
  -I"$ns/jsc" -I"$ns/common" -isystem "$sdk/include")
clang++ "${napi_flags[@]}" -c "$build/jsc-api.cpp" -o "$build/jsc-api.o"
clang++ "${napi_flags[@]}" -c src/jsc/addons.cpp -o "$build/addons.o"
# Keep JSC's C API only, with the matching system ICU major. Do not export
# WebKit's internal allocator, C++ symbols or globals into other libraries.
api=(JSContextGroupCreate JSContextGroupRelease JSGlobalContextCreateInGroup
  JSGlobalContextRelease JSContextGetGlobalObject JSEvaluateScript
  JSStringCreateWithCharacters JSStringRelease JSStringGetMaximumUTF8CStringSize
  JSStringGetUTF8CString JSValueToStringCopy JSValueMakeUndefined JSObjectMakeFunctionWithCallback
  JSObjectSetProperty JSValueMakeString TBInstallModules JSGlobalContextSetUnhandledRejectionCallback
  TBHeapStats TBDrainTasks TBLoadAddon TBPollAddons TBReleaseAddons TBAddonPending)
printf '{ global: %s napi_*; node_api_*; local: *; };\n' "$(printf '%s; ' "${api[@]}")" > "$build/exports.map"
read -r -a flags <<< "${LDFLAGS:-}"
for symbol in "${api[@]}"; do flags+=("-Wl,-u,$symbol"); done
stage=$(mktemp -d "$out/.jsc.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
clang++ -shared -fuse-ld=lld -Wl,--gc-sections,-Bsymbolic,-z,defs,-s \
  -Wl,--thinlto-jobs=4,--thinlto-cache-dir="$build/lto",--lto-O1 \
  -Wl,--version-script="$build/exports.map" "${flags[@]}" "$build/mi.o" "$build/modules.o" \
  "$build/jsc-api.o" "$build/addons.o" \
  -L"$sdk/lib" -lJavaScriptCore -lWTF -lbmalloc -l:libicui18n.so.78 -l:libicuuc.so.78 -ldl -pthread -latomic \
  -o "$stage/libtb-jsc.so"
cp "$ns/LICENSE" "$out/NativeScript-LICENSE"
mv "$stage/libtb-jsc.so" "$out/libtb-jsc.so"
wc -c "$out/libtb-jsc.so"
