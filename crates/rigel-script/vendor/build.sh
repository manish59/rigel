#!/usr/bin/env bash
# Regenerates the vendored sandbox libraries in this directory from the npm
# registry. Needs node + npm. Usage: ./build.sh
# Output: <name>.js (minified UMD/IIFE) + licenses/<name>.LICENSE.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
cd "$work"
mkdir -p pack b/shims "$here/licenses"

# Pinned versions (Postman's sandbox ships these major lines).
for p in lodash@4.17.21 moment@2.30.1 uuid@8.3.2 chai@4.5.0 ajv@6.12.6 tv4@1.3.0; do
  (cd pack && npm pack "$p" --silent >/dev/null)
done
for f in pack/*.tgz; do n="$(basename "$f")"; n="${n%%-[0-9]*}"; mkdir -p "x/$n"; tar xzf "$f" -C "x/$n"; done

cd b
npm init -y >/dev/null
npm i --silent esbuild@0.25.0 xml2js@0.6.2 cheerio@1.0.0 crypto-js@4.2.0 events@3.3.0 buffer@6.0.3 csv-parse@5.6.0
E=node_modules/.bin/esbuild
strip() { sed -e '/^\/\/# sourceMappingURL=/d' "$1" > "$2"; }

# Prebuilt UMD bundles.
strip ../x/lodash/package/lodash.min.js "$here/lodash.js"
strip ../x/moment/package/min/moment.min.js "$here/moment.js"
strip ../x/uuid/package/dist/umd/uuid.min.js "$here/uuid.js"
strip ../x/ajv/package/dist/ajv.min.js "$here/ajv.js"
# Unminified upstream UMD builds: minified with esbuild (no bundling).
$E ../x/chai/package/chai.js --minify --legal-comments=none --outfile="$here/chai.js" --log-level=error
$E ../x/tv4/package/tv4.js --minify --legal-comments=none --outfile="$here/tv4.js" --log-level=error

# Packages without a browser bundle on npm: bundled with esbuild.
cat > shims/stream.js <<'EOS'
function Stream() {}
Stream.Stream = Stream; Stream.Readable = Stream; Stream.Writable = Stream; Stream.Transform = Stream;
module.exports = Stream;
EOS
cat > shims/timers.js <<'EOS'
module.exports = { setImmediate: function (f) { var a = Array.prototype.slice.call(arguments, 1); Promise.resolve().then(function () { f.apply(null, a); }); }, clearImmediate: function () {} };
EOS
echo 'module.exports = {};' > shims/empty.js
echo 'export { Buffer } from "buffer";' > buffer-inject.js
cat > csv-entry.js <<'EOS'
import { parse } from "csv-parse/sync";
module.exports = parse;
EOS
$E node_modules/xml2js/lib/xml2js.js --bundle --minify --legal-comments=none --platform=neutral --main-fields=main --format=iife --global-name=__m \
  --alias:events=events --alias:stream=./shims/stream.js --alias:timers=./shims/timers.js \
  --alias:buffer=./shims/empty.js --alias:string_decoder=./shims/empty.js --alias:util=./shims/empty.js \
  --outfile="$here/xml2js.js" --log-level=error
$E node_modules/crypto-js/index.js --bundle --minify --legal-comments=none --platform=neutral --main-fields=main --format=iife --global-name=__m \
  --alias:crypto=./shims/empty.js --outfile="$here/crypto-js.js" --log-level=error
$E node_modules/cheerio/dist/browser/slim.js --bundle --minify --legal-comments=none --platform=browser --format=iife --global-name=__m \
  --outfile="$here/cheerio.js" --log-level=error
$E csv-entry.js --bundle --minify --legal-comments=none --platform=neutral --main-fields=main --format=iife --global-name=__m --inject:./buffer-inject.js \
  --outfile="$here/csv-parse-sync.js" --log-level=error

# Licenses (bundled dependencies are concatenated).
lic() {
  out="$here/licenses/$1.LICENSE"; : > "$out"; shift
  for f in "$@"; do
    if [ -f "$f" ]; then echo "=== $f ===" >> "$out"; cat "$f" >> "$out"; echo >> "$out"; fi
  done
}
lic lodash ../x/lodash/package/LICENSE
lic moment ../x/moment/package/LICENSE
lic uuid ../x/uuid/package/LICENSE.md
lic chai ../x/chai/package/LICENSE
lic ajv ../x/ajv/package/LICENSE
lic tv4 ../x/tv4/package/LICENSE.txt
lic crypto-js node_modules/crypto-js/LICENSE
lic xml2js node_modules/xml2js/LICENSE node_modules/sax/LICENSE node_modules/xmlbuilder/LICENSE node_modules/events/LICENSE
lic csv-parse-sync node_modules/csv-parse/LICENSE node_modules/buffer/LICENSE node_modules/base64-js/LICENSE node_modules/ieee754/LICENSE
lic cheerio node_modules/cheerio/LICENSE node_modules/htmlparser2/LICENSE node_modules/domhandler/LICENSE node_modules/domutils/LICENSE node_modules/dom-serializer/LICENSE node_modules/css-select/LICENSE node_modules/css-what/LICENSE node_modules/entities/LICENSE node_modules/nth-check/LICENSE
rm -rf "$work"
