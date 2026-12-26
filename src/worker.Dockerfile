FROM rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS worker
RUN apt-get -o APT::Update::Error-Mode=any update && apt-get upgrade -y --no-install-recommends && apt-get install -y --no-install-recommends \
    build-essential file patch pkg-config libssl-dev clang cmake git curl ca-certificates procps xz-utils unzip libxdo-dev mesa-vulkan-drivers \
    python3 python3-pip python3-venv python3-dev \
    libasound2-dev libfontconfig1-dev libfreetype-dev libgl1-mesa-dev libgtk-3-dev libwayland-dev \
    libx11-dev libxcursor-dev libxi-dev libxkbcommon-dev libxrandr-dev libudev-dev xvfb \
    && test ! -e /usr/bin/ssh && test ! -e /usr/bin/wget \
    && rm -rf /var/lib/apt/lists/*
# Scope the signed backports index to the headers only (CVE-2026-143060).
RUN --mount=type=tmpfs,target=/tmp/headers set -eu; \
    cd /tmp/headers; \
    printf '%s\n' 'deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] https://deb.debian.org/debian trixie-backports main' > backports.list; \
    backports() { apt-get -o Dir::Etc::sourcelist=/tmp/headers/backports.list -o Dir::Etc::sourceparts=- -o Dir::State::lists=/tmp/headers/lists "$@"; }; \
    mkdir -p lists/partial; \
    backports -o APT::Update::Error-Mode=any update; \
    backports install -y --only-upgrade --no-install-recommends --no-remove linux-libc-dev; \
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' linux-libc-dev)" ge 7.3.7-1; \
    backports check
RUN set -eux; \
    case "$(dpkg --print-architecture)" in \
        amd64) node_arch=x64; node_sha256=e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17 ;; \
        arm64) node_arch=arm64; node_sha256=1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31 ;; \
        ppc64el) node_arch=ppc64le; node_sha256=1b9c39f20f4eaa1c54b2627effd91141c9c069e57dcc395d3bfe57e62d45ef72 ;; \
        s390x) node_arch=s390x; node_sha256=5051aa0174448b533fb43a470de638111931d9b4e3d136a238070fe3358a0046 ;; \
        *) echo "Unsupported Node.js worker architecture: $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac; \
    curl --proto '=https' --proto-redir '=https' -fsSL "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-${node_arch}.tar.xz" -o /tmp/node.tar.xz; \
    printf '%s  %s\n' "$node_sha256" /tmp/node.tar.xz | sha256sum -c -; \
    tar -xJf /tmp/node.tar.xz --strip-components=1 -C /usr/local; \
    rm -f /tmp/node.tar.xz; \
    test "$(node --version)" = v24.24.0; \
    curl --proto '=https' --proto-redir '=https' -fsSL "https://registry.npmjs.org/npm/-/npm-12.2.3.tgz" -o /tmp/npm.tgz; \
    echo "fa0711dd513fa1386bbad3962a292cb813461cb57dedf07d6eb7efe76dffe897  /tmp/npm.tgz" | sha256sum -c -; \
    npm install --global /tmp/npm.tgz --offline --ignore-scripts --no-audit --no-fund --cache /tmp/apollo-image-npm-cache; \
    rm -f /tmp/npm.tgz; \
    rm -rf /tmp/apollo-image-npm-cache; \
    test "$(npm --version)" = 12.2.3
# Local tar 8 port for npm 12.2.3. Reassess all consumers before updating npm.
RUN --mount=type=tmpfs,target=/tmp/npm-update set -eu; \
    cd /usr/local/lib/node_modules/npm/node_modules; \
    test "$(node -p 'require("./tar/package.json").version')" = 7.5.22; \
    curl --proto '=https' --proto-redir '=https' -fsSL https://registry.npmjs.org/tar/-/tar-8.1.12.tgz -o /tmp/npm-update/tar.tgz; \
    echo "002aba3677e222829f8f3800e537bce7259a95ff0f6c7e2e9a300eaccf9669a0  /tmp/npm-update/tar.tgz" | sha256sum -c -; \
    mv tar /tmp/npm-update/original; mkdir tar; \
    tar -xzf /tmp/npm-update/tar.tgz --strip-components=1 --no-same-owner -C tar; \
    test "$(node -p 'require("./tar/package.json").version')" = 8.1.12
RUN --network=none <<'MIGRATE'
set -eu
cd /usr/local/lib/node_modules/npm
sha256sum -c - <<'HASHES'
3505d44ebff0d0a0eac3372a0b3bd61d7278e4dab0b5af84c310fe23a8c627cd  package.json
9e94fa709325911bbfbce7617209ab3aceabce938f240b03a6ed0d5780b8ff2e  node_modules/pacote/package.json
f474d7e9a0a6e4f4cba59f2dc0d51faefad21e4af55b56ccea212e1a426d85b9  node_modules/libnpmdiff/package.json
038c5fdecbe6b54483dc803a74530ce0efb85e6460fa5875d81c2aa5d59a84b9  node_modules/node-gyp/package.json
4e2b3f4dd2d35e3eb31fe27c91ca89798e832aa813db946c8773fffab50ceae6  lib/utils/tar.js
2db24308b3221cb1a0260c654961727c648c4490d8910c0c10c1f4c24e0546c5  lib/commands/stage/download.js
b7d5a642322323017f778d113729a87dd340d4155bab90c44089b8b0ffced486  node_modules/pacote/lib/fetcher.js
8ac1c50bdb3a74d6c3e3730185b681fe3f474b3e907cc0614b905338c3b55339  node_modules/pacote/lib/dir.js
87c387d44fea5d1aaef41decd6896e19c45a8a8dfd560334777db2f2cf02a840  node_modules/pacote/lib/util/tar-create-options.js
fb5db8efd2c8c708ab556ceeaa808083032b6ef6a4f86e843c9aef3e55e0a2a7  node_modules/libnpmdiff/lib/tarball.js
945beeab5e36f3f0097570fb52767e51b1dd0fb5b214c32ac3028f71ea37a9f2  node_modules/libnpmdiff/lib/untar.js
f0a0017fec48692a8eb8922b6eaff8d12f4a4eb1af4e42f23efa3e8797dff2c3  node_modules/node-gyp/lib/install.js
HASHES
patch --batch --forward --fuzz=0 -p1 <<'DIFF'
--- a/package.json
+++ b/package.json
@@ -111,3 +111,3 @@
     "supports-color": "^10.2.2",
-    "tar": "^7.5.22",
+    "tar": "8.1.12",
     "text-table": "~0.2.0",
--- a/node_modules/pacote/package.json
+++ b/node_modules/pacote/package.json
@@ -64,3 +64,3 @@
     "ssri": "^14.0.0",
-    "tar": "^7.4.3"
+    "tar": "8.1.12"
   },
--- a/node_modules/libnpmdiff/package.json
+++ b/node_modules/libnpmdiff/package.json
@@ -56,3 +56,3 @@
     "pacote": "^22.0.0",
-    "tar": "^7.5.1"
+    "tar": "8.1.12"
   },
--- a/node_modules/node-gyp/package.json
+++ b/node_modules/node-gyp/package.json
@@ -30,3 +30,3 @@
     "semver": "^7.3.5",
-    "tar": "^7.5.4",
+    "tar": "8.1.12",
     "tinyglobby": "^0.2.12",
--- a/lib/utils/tar.js
+++ b/lib/utils/tar.js
@@ -56,4 +56,5 @@
   // reads contents of tarball
-  const stream = tar.t({
-    onentry (entry) {
+  await tar.list({
+    input: tarball,
+    onEntry (entry) {
       totalEntries++
@@ -72,3 +73,2 @@
   })
-  stream.end(tarball)

--- a/lib/commands/stage/download.js
+++ b/lib/commands/stage/download.js
@@ -47,12 +47,7 @@
     let manifestJson
-    const stream = tar.t({
-      onentry (entry) {
+    await tar.list({
+      input: tarballData,
+      async onEntry (entry) {
         if (entry.path === 'package/package.json') {
-          const chunks = []
-          entry.on('data', c => chunks.push(c))
-          entry.on('end', () => {
-            manifestJson = JSON.parse(Buffer.concat(chunks).toString())
-          })
-        } else {
-          entry.resume()
+          manifestJson = JSON.parse(await entry.text())
         }
@@ -60,4 +55,2 @@
     })
-    // node-tar uses Minipass which processes synchronously on .end()
-    stream.end(tarballData)
     if (!manifestJson) {
--- a/node_modules/pacote/lib/fetcher.js
+++ b/node_modules/pacote/lib/fetcher.js
@@ -387,24 +387,9 @@

-  #extract (dest, tarball) {
-    const extractor = tar.x(this.#tarxOptions({ cwd: dest }))
-    const p = new Promise((resolve, reject) => {
-      extractor.on('end', () => {
-        resolve({
-          resolved: this.resolved,
-          integrity: this.integrity && String(this.integrity),
-          from: this.from,
-        })
-      })
-
-      extractor.on('error', er => {
-        log.warn('tar', er.message)
-        log.silly('tar', er)
-        reject(er)
-      })
-
-      tarball.on('error', er => reject(er))
-    })
-
-    tarball.pipe(extractor)
-    return p
+  async #extract (dest, tarball) {
+    await tar.extract({ ...this.#tarxOptions({ cwd: dest }), input: tarball })
+    return {
+      resolved: this.resolved,
+      integrity: this.integrity && String(this.integrity),
+      from: this.from,
+    }
   }
@@ -428,3 +413,3 @@
       cwd,
-      noChmod: true,
+      chmod: false,
       noMtime: true,
--- a/node_modules/pacote/lib/dir.js
+++ b/node_modules/pacote/lib/dir.js
@@ -1,4 +1,3 @@
 const { resolve, join } = require('node:path')
-const { mkdtemp, writeFile, rm } = require('node:fs/promises')
-const { tmpdir } = require('node:os')
+const { Readable } = require('node:stream')
 const packlist = require('npm-packlist')
@@ -84,7 +83,4 @@
       .then(async files => {
-        const { options, cleanup } = await this.#tarOptions()
-        const source = tar.c(options, files)
-        // the strip temp file must outlive content consumption, so clean up once the stream is done
-        source.once('end', cleanup)
-        source.once('error', cleanup)
+        const options = await this.#tarOptions()
+        const source = Readable.from(tar.create(options, files), { objectMode: false })
         return source.on('error', er => stream.emit('error', er)).pipe(stream)
@@ -104,3 +100,3 @@
     if (!('patchedDependencies' in pkgJson.content)) {
-      return { options, cleanup: () => {} }
+      return options
     }
@@ -115,26 +111,11 @@

-    // write the stripped copy to a temp dir, removing it if the write itself fails.
-    const dir = await mkdtemp(join(tmpdir(), 'pacote-pack-'))
-    const strippedPath = join(dir, 'package.json')
-    try {
-      await writeFile(strippedPath, stripped)
-    } catch (er) {
-      /* istanbul ignore next - writing to a freshly created temp dir is not deterministically failable */
-      await rm(dir, { recursive: true, force: true })
-      /* istanbul ignore next */
-      throw er
-    }
-    const size = Buffer.byteLength(stripped)
-
-    // point only the top-level package.json entry at the stripped copy; every other file is untouched.
-    // onWriteEntry runs before the tar header and the file's hardlink check, so size and nlink here are honored.
-    options.onWriteEntry = (entry) => {
+    const setBinMode = options.onWriteEntry
+    options.onWriteEntry = entry => {
+      setBinMode(entry)
       if (entry.path === 'package.json') {
-        entry.absolute = strippedPath
-        entry.stat.size = size
-        entry.stat.nlink = 1
+        entry.body = Buffer.from(stripped)
+        entry.size = entry.body.length
       }
     }
-
-    return { options, cleanup: () => rm(dir, { recursive: true, force: true }) }
+    return options
   }
--- a/node_modules/pacote/lib/util/tar-create-options.js
+++ b/node_modules/pacote/lib/util/tar-create-options.js
@@ -18,7 +18,6 @@
   // .npmignore or package.json "files", etc.
-  filter: (path, stat) => {
-    if (isPackageBin(manifest, path)) {
-      stat.mode |= 0o111
+  onWriteEntry: entry => {
+    if (isPackageBin(manifest, entry.path)) {
+      entry.mode |= 0o111
     }
-    return true
   },
--- a/node_modules/libnpmdiff/lib/tarball.js
+++ b/node_modules/libnpmdiff/lib/tarball.js
@@ -17,3 +17,3 @@
     .then(files =>
-      tar.c(tarCreateOptions(manifest), files).concat()
+      require('node:stream/consumers').buffer(tar.create(tarCreateOptions(manifest), files))
     )
--- a/node_modules/libnpmdiff/lib/untar.js
+++ b/node_modules/libnpmdiff/lib/untar.js
@@ -10,4 +10,6 @@
 const untar = ({ files, refs }, { filterFiles, item, prefix }) => {
-  tar.list({
-    filter: (path, entry) => {
+  tar.listSync({
+    input: item,
+    onEntry: entry => {
+      const path = entry.path
       const fileMatch = () =>
@@ -39,3 +41,3 @@
         try {
-          content = entry.concat()
+          content = Buffer.from(entry.bytes())
         } catch (e) {
@@ -56,6 +58,3 @@
   })
-    .on('error', /* istanbul ignore next */ e => {
-      throw e
-    })
-    .end(item)
+
 }
--- a/node_modules/node-gyp/lib/install.js
+++ b/node_modules/node-gyp/lib/install.js
@@ -233,3 +233,4 @@
               }),
-              tar.extract({
+              async input => tar.extract({
+                input,
                 strip: 1,
DIFF
MIGRATE
# init-package-json is the only consumer. Keep the npm init template contract.
RUN --network=none --mount=type=tmpfs,target=/tmp/init <<'INIT'
set -eu
cd /usr/local/lib/node_modules/npm/node_modules
sha256sum -c - <<'SOURCES'
816d2f8927475a11f6f4bf3408b2ff0c28970f6cb63e3c1892c36da69e7d7013  init-package-json/package.json
ea5586c7eee2ff5fd32cf722af7cac91b709bd4a9672f63443c5d3317f47212f  init-package-json/lib/init-package-json.js
992e703c854191d48f46cf124fd8d42c830a6c1533b97949db0d65ff8f698871  promzard/package.json
SOURCES
mv promzard /tmp/init/removed
cd init-package-json
sed -i '/"promzard":/d' package.json
sed -i "s|require('promzard')|require('./init-template.js')|;s/promzard/loadTemplate/g" lib/init-package-json.js
test ! -e lib/init-template.js
cat > lib/init-template.js <<'ENGINE'
const { readFile } = require('node:fs/promises')
const { createRequire, Module } = require('node:module')
const path = require('node:path')
const { compileFunction } = require('node:vm')
const { randomUUID } = require('node:crypto')
const { promisify } = require('node:util')
const { read } = require('read')

// npm init modules are trusted user scripts. Only the script supplies code.
const inputs = ['yes', 'config', 'filename', 'dirname', 'basename', 'package']
const bindings = ['prompt', '__filename', '__dirname', '__basename', 'module', 'require', 'exports']

function register (questions, args) {
  const options = {}
  for (const arg of args) {
    if (typeof arg === 'string') {
      options[options.prompt ? 'default' : 'prompt'] = arg
    } else if (typeof arg === 'function') {
      options.transform = arg
    } else if (arg && typeof arg === 'object') {
      for (const key of ['prompt', 'default', 'transform']) {
        if (arg[key] !== undefined) options[key] = arg[key]
      }
    }
  }
  const id = randomUUID()
  questions.set(id, options)
  return id
}

async function ask ({ prompt, default: fallback, transform }) {
  for (;;) {
    const answer = await read({ prompt: prompt + ':', default: fallback })
    try {
      const result = transform ? await transform(answer) : answer
      if (result instanceof Error && result.notValid) throw result
      return result
    } catch (error) {
      if (!error?.notValid) throw error
      console.log(error.message)
    }
  }
}

async function resolveFields (fields, context, questions) {
  for (const key of Object.keys(fields)) {
    while (typeof fields[key] === 'function') {
      const field = fields[key]
      fields[key] = await (field.length ? promisify(field) : field).call(context)
    }
    const value = fields[key]
    if (questions.has(value)) {
      fields[key] = await ask({ prompt: key, default: context[key], ...questions.get(value) })
    } else if (value && typeof value === 'object') {
      await resolveFields(value, context, questions)
    }
  }
}

module.exports = async function loadTemplate (file, values, { backupFile } = {}) {
  if (Object.keys(values).some(key => !inputs.includes(key))) {
    throw new TypeError('Invalid prompt context key')
  }
  let source
  try {
    source = await readFile(file, 'utf8')
  } catch (error) {
    if (!backupFile) throw error
    file = backupFile
    source = await readFile(file, 'utf8')
  }
  const questions = new Map()
  const local = new Module(file, module)
  local.filename = file
  local.loaded = true
  const load = createRequire(file)
  local.require = load
  local.paths = load.resolve.paths('init-package-json')
  const context = {
    ...values,
    prompt: (...args) => register(questions, args),
    __filename: file,
    __dirname: path.dirname(file),
    __basename: path.basename(file),
    module: local,
    require: load,
    exports: local.exports,
  }
  const names = [...inputs, ...bindings]
  compileFunction(source, names, { filename: file }).apply(context, names.map(key => context[key]))
  context.res = local.exports
  await resolveFields(local.exports, context, questions)
  return local.exports
}
ENGINE
node <<'VERIFY'
const assert = require('node:assert/strict')
const fs = require('node:fs')
const load = require('./lib/init-template.js')
const file = '/tmp/init/user.js'
fs.writeFileSync('/tmp/init/value.js', 'module.exports = 42')
fs.writeFileSync(file, `
  exports.n = require('./value')
  exports.name = package.name
  exports.nested = { value: async () => this.res.n }
  exports.path = cb => cb(null, require.resolve('./value'))
`)
async function verify () {
  assert.throws(() => require.resolve('promzard'), { code: 'MODULE_NOT_FOUND' })
  await assert.rejects(load('/tmp/init/absent', { 'invalid-key': true }), /Invalid prompt context key/)
  await assert.rejects(load(file, { require: null }), /Invalid prompt context key/)
  const values = { package: { name: 'local' } }
  assert.deepEqual(await load('/tmp/init/absent', values, { backupFile: file }),
    { n: 42, name: 'local', nested: { value: 42 }, path: '/tmp/init/value.js' })
  fs.writeFileSync(file, 'module.exports = { ok: yes }')
  assert.deepEqual(await load(file, { yes: true }), { ok: true })
}
verify().catch(error => { console.error(error); process.exitCode = 1 })
VERIFY
cd /tmp/init
export npm_config_cache=/tmp/init/cache npm_config_offline=true
mkdir standard custom
cd standard
npm init -y
node -e 'require("node:assert/strict").equal(require("./package.json").name,"standard")'
cd ../custom
printf '%s\n' 'exports.name = "custom-name"; exports.version = "1.2.3"; exports.description = prompt("label", "default", s => s.toUpperCase())' > ../custom.js
printf 'hello\n' | npm init -y --init-module=/tmp/init/custom.js
node -e 'const p=require("./package.json");const a=require("node:assert/strict");a.equal(p.name,"custom-name");a.equal(p.version,"1.2.3");a.equal(p.description,"HELLO")'
INIT
RUN --network=none --mount=type=tmpfs,target=/tmp/check <<'TEST'
set -eu
export npm_config_cache=/tmp/check/cache npm_config_offline=true
cd /tmp/check
mkdir pkg client
cd pkg
printf '%s\n' '{"name":"example","version":"1.0.0","bin":"cli.js","patchedDependencies":{"private":"local.patch"}}' > package.json
printf '#!/usr/bin/env node\nconsole.log(123)\n' > cli.js
npm pack --json > ../meta

node -e 'const p=JSON.parse(require("fs").readFileSync("../meta")).example; if(p.entryCount !== 2 || !(p.files.find(f=>f.path==="cli.js").mode & 0o111)) throw Error("bin mode or entry count")'
cd ../client
npm init -y
npm install --no-audit --ignore-scripts ../pkg/example-1.0.0.tgz
npm ci --no-audit --ignore-scripts
test "$(node_modules/.bin/example)" = 123
node -e 'if ("patchedDependencies" in require("./node_modules/example/package.json")) throw Error("not stripped")'
echo changed > node_modules/example/cli.js
npm diff --diff=example --diff=file:../pkg --diff-name-only > diff.txt
grep -Fx cli.js diff.txt
printf 'invalid archive' > invalid.tgz
if npm install --fetch-retries=0 --no-audit --ignore-scripts ./invalid.tgz 2>invalid.log; then exit 1; fi
grep -q TAR_BAD_ARCHIVE invalid.log
node -e 'const p=require("./package-lock.json"); p.packages["node_modules/example"].integrity="sha512-"+Buffer.alloc(64).toString("base64"); require("fs").writeFileSync("package-lock.json",JSON.stringify(p))'
if npm ci --no-audit --ignore-scripts --fetch-retries=0 2>integrity.log; then exit 1; fi
grep -q EINTEGRITY integrity.log
test ! -f node_modules/example/cli.js
cd /tmp/check
node <<'LOOP'
const http = require('node:http')
const fs = require('node:fs')
const { createHash } = require('node:crypto')
const { promisify } = require('node:util')
const exec = promisify(require('node:child_process').execFile)
const assert = require('node:assert/strict')
const npm = '/usr/local/lib/node_modules/npm'
const tar = require(npm + '/node_modules/tar')
const archive = fs.readFileSync('pkg/example-1.0.0.tgz')
const stage = '12345678-1234-4234-8234-123456789012'
const headers = 'node-v24.24.0-headers.tar.gz'
fs.mkdirSync('node/include/node', {recursive:true})
fs.writeFileSync('node/include/node/test.h', 'ok')
fs.writeFileSync('node/ignored.txt', 'ignored')
tar.createSync({file:headers,gzip:true},['node'])
const data = fs.readFileSync(headers)
let bad = false
const server = http.createServer((req, res) => {
  if(req.url === '/v24.24.0/' + headers) return res.end(data)
  if(req.url === '/v24.24.0/SHASUMS256.txt') {
    const hash = createHash('sha256').update(bad ? archive : data).digest('hex')
    return res.end(hash + '  ' + headers + '\n')
  }
  if(req.url === '/-/stage/' + stage + '/tarball') return res.end(archive)
  res.writeHead(404).end()
})
server.listen(0,'127.0.0.1',async () => {
  const url = 'http://127.0.0.1:' + server.address().port
  const run = (dir) => exec(process.execPath,[npm+'/node_modules/node-gyp/bin/node-gyp.js','install','24.24.0','--devdir='+process.cwd()+'/'+dir,'--dist-url='+url])
  try {
    await run('good')
    assert.equal(fs.readFileSync('good/24.24.0/include/node/test.h','utf8'),'ok')
    assert(!fs.existsSync('good/24.24.0/ignored.txt'))
    bad = true
    await assert.rejects(run('bad'), /not match remote/)
    assert(!fs.existsSync('bad/24.24.0/include/node/test.h'))
    await exec('npm',['stage','download',stage,'--registry='+url,'--offline=false','--fetch-retries=0'])
    assert.deepEqual(fs.readFileSync('example-1.0.0-'+stage+'.tgz'),archive)
  } finally { server.close() }
})
LOOP
TEST
RUN --network=none --mount=type=tmpfs,target=/tmp/npm-check set -eu; \
    export npm_config_cache=/tmp/npm-check/cache npm_config_offline=true; \
    mkdir /tmp/npm-check/pkg /tmp/npm-check/client; cd /tmp/npm-check/pkg; \
    npm init -y; npm pack; cd ../client; \
    npm install --no-audit --ignore-scripts ../pkg/pkg-1.0.0.tgz; \
    npm ci --no-audit --ignore-scripts; \
    test "$(node -p 'require("./node_modules/pkg/package.json").version')" = 1.0.0
# Pin and verify fnm without changing the existing pinned Node/npm toolchain.
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
      amd64) asset=fnm-linux.zip; checksum=7807664f39d39fc518da1c35ba0181e4b3267603c4b1dedeb4b5fc6ae440a224 ;; \
      arm64) asset=fnm-arm64.zip; checksum=4eaff58b2c5bf30d0934027572dd0b5bbb60d2a1af309230b53662d4b1d45599 ;; \
      *) echo "fnm unavailable on this architecture; retaining pinned system Node"; exit 0 ;; \
    esac; \
    url="https://github.com/Schniz/fnm/releases/download/v1.39.0/$asset"; \
    if http=$(curl --fail --location --retry 3 --retry-max-time 120 --connect-timeout 10 --max-time 60 --silent --show-error --write-out '%{http_code}' "$url" -o /tmp/fnm.zip); then :; \
    else rc=$?; \
      if [ "$rc" = 22 ] && [ "$http" = 618 ]; then \
        rm -f /tmp/fnm.zip; \
        echo 'APOLLO_FNM_REFRESH_618' >&2; \
        if http=$(curl --fail --location --silent --show-error --connect-timeout 10 --max-time 60 --header 'Cache-Control: no-cache' --write-out '%{http_code}' "$url?apollo_refresh=$(date +%s%N)" -o /tmp/fnm.zip); then rc=0; else rc=$?; fi; \
      fi; \
      if [ "$rc" != 0 ]; then printf 'APOLLO_FNM_DOWNLOAD_FAILED curl=%s http=%s\n' "$rc" "$http" >&2; exit "$rc"; fi; \
    fi; \
    if ! echo "$checksum  /tmp/fnm.zip" | sha256sum --check --status; then echo 'APOLLO_FNM_CHECKSUM_FAILED' >&2; exit 1; fi; \
    unzip -j /tmp/fnm.zip fnm -d /usr/local/bin; \
    chmod 755 /usr/local/bin/fnm; \
    rm /tmp/fnm.zip; \
    fnm --version
ENV FNM_DIR=/opt/apollo-fnm APOLLO_OFFICE_FNM=1
RUN rustup component add rustfmt clippy && rustup target add wasm32-unknown-unknown \
    && npm install -g pnpm yarn --cache /tmp/apollo-image-npm-cache \
    && rm -rf /tmp/apollo-image-npm-cache \
    && pip3 install --break-system-packages --no-cache-dir pytest
# Debian 13 ships Go 1.24.4. Import only the official toolchain, not its OS.
COPY --from=golang:1.27.5-trixie@sha256:9e90ede802d84ae4c908cea5ebd9751386bd5c925d94e51c45b38844341e4e50 /usr/local/go/ /usr/local/go/
RUN ln -s /usr/local/go/bin/go /usr/bin/go && ln -s /usr/local/go/bin/gofmt /usr/bin/gofmt \
    && test "$(go env GOVERSION)" = go1.27.5 && printf "package main\n" | gofmt >/dev/null
ENV CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0 PIP_BREAK_SYSTEM_PACKAGES=1
WORKDIR /work
# Rebuild the Debian package with selected Noble security patches. Only the
# resulting library enters the worker. The upstream test data is build-only.
FROM worker AS xmlbuild
RUN set -e; apt-get -o APT::Update::Error-Mode=any update && apt-get install -y --no-install-recommends debhelper liblzma-dev rename zlib1g-dev
WORKDIR /tmp/xml-build
RUN --network=none <<'XMLFIX'
cat > /tmp/xml-build/CVE-2026-6653.patch <<'PATCH'
Description: Preserve parser input ownership after a fatal DTD error
 Backport the two upstream parser fixes needed for CVE-2026-6653. The
 narrow change keeps the CVE-2021-3541 entity limits and does not change
 public libxml2 structures or the package ABI.
Author: Apollo Office
Origin: upstream, commits f19a9510 and e129c1d1 (selective backport)
Forwarded: not-needed
--- a/parser.c
+++ b/parser.c
@@ -2223,1 +2223,1 @@ xmlSkipBlankChars(xmlParserCtxtPtr ctxt) {
-	while (1) {
+	while (ctxt->instate != XML_PARSER_EOF) {
@@ -2315,4 +2315,2 @@ xmlPushInput(xmlParserCtxtPtr ctxt, xmlParserInputPtr input) {
     ret = inputPush(ctxt, input);
-    if (ctxt->instate == XML_PARSER_EOF)
-        return(-1);
     GROW;
PATCH
XMLFIX
RUN set -e -u; \
    base=https://deb.debian.org/debian/pool/main/libx/libxml2/libxml2_2.12.7+dfsg+really2.9.14; \
    curl -fsS "$base.orig.tar.xz" -o upstream.tar.xz; \
    curl -fsS "$base-2.1+deb13u3.debian.tar.xz" -o debian.tar.xz; \
    curl --proto '=https' --proto-redir '=https' -fsSL https://launchpad.net/ubuntu/+archive/primary/+sourcefiles/libxml2/2.9.14+dfsg-1.3ubuntu3.10/libxml2_2.9.14+dfsg-1.3ubuntu3.10.debian.tar.xz -o noble.tar.xz; \
    echo "4fe913dec8b1ab89d13b489b419a8203176ea39e931eaa0d25b17eafb9c279e9  upstream.tar.xz" | sha256sum -c -; \
    echo "3b6d265f482d6a8fbe3c056d2006fb3b563b4a838f7258b388ac5f0b29206921  debian.tar.xz" | sha256sum -c -; \
    echo "d2d821830eb60edbcfcbe30e2827420e9e439e98c85c812352969cdda764d60b  noble.tar.xz" | sha256sum -c -; \
    curl --proto '=https' --proto-redir '=https' -fsSL https://download.gnome.org/sources/libxml2/2.9/libxml2-2.9.14.tar.xz -o fixtures.tar.xz; \
    echo "60d74a257d1ccec0475e749cba2f21559e48139efba6ff28224357c7c798dfee  fixtures.tar.xz" | sha256sum -c -; \
    curl --proto '=https' --proto-redir '=https' -fsSL https://api.launchpad.net/1.0/bugs/2141260/+attachment/5944402/data -o cve-2026-6653.xml; \
    echo "748d3eb30c5ea70f33ca161cbc5787e3de08968bfd7317bedd607887c35e9d13  cve-2026-6653.xml" | sha256sum -c -; \
    mkdir src; chown nobody:nogroup . src
USER nobody
RUN --network=none set -eu; cd src; \
    tar -xf ../upstream.tar.xz --strip-components=1; tar -xf ../debian.tar.xz; \
    tar -xf ../fixtures.tar.xz --strip-components=1 libxml2-2.9.14/test libxml2-2.9.14/result; \
    for id in 86140 74860 86138 86142 86143 86144; do \
        file="CVE-2026-$id.patch"; \
        tar -xf ../noble.tar.xz "debian/patches/$file"; \
        echo "$file" >> debian/patches/series; \
    done; \
    cp ../CVE-2026-6653.patch debian/patches/CVE-2026-6653.patch; \
    echo CVE-2026-6653.patch >> debian/patches/series; \
    version=2.12.7+dfsg+really2.9.14-2.1+deb13u3; \
    test "$(dpkg-parsechangelog -S Version)" = "$version"; \
    { printf 'libxml2 (%s+apollo1) trixie; urgency=high\n\n  * Backport Noble security patches and the ABI-preserving CVE-2026-6653 fix.\n\n -- Apollo Office <build@example.invalid>  Wed, 23 Dec 2026 00:00:00 +0000\n\n' "$version"; cat debian/changelog; } > changelog.new; \
    mv changelog.new debian/changelog; \
    printf '\nexecute_after_dh_auto_test-arch:\n\t$(MAKE) -C builddir/main check\n\ttouch ../checked\n' >> debian/rules; \
    dpkg-buildpackage -B -Pnopython -j4 --no-sign; \
    test -f ../checked
RUN --network=none <<'XMLCVE'
set -eu
check_dir=/tmp/xml-build/cve-check
mkdir -p "$check_dir"
package="/tmp/xml-build/libxml2_2.12.7+dfsg+really2.9.14-2.1+deb13u3+apollo1_$(dpkg --print-architecture).deb"
dev_package="/tmp/xml-build/libxml2-dev_2.12.7+dfsg+really2.9.14-2.1+deb13u3+apollo1_$(dpkg --print-architecture).deb"
dpkg-deb -x "$package" "$check_dir/package"
dpkg-deb -x "$dev_package" "$check_dir/dev"
cat > "$check_dir/repro.c" <<'C'
#include <libxml/parser.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    FILE *file;
    long length;
    char *data;
    xmlDocPtr document;

    if (argc != 2 || (file = fopen(argv[1], "rb")) == NULL)
        return 2;
    if (fseek(file, 0, SEEK_END) != 0 || (length = ftell(file)) < 0 ||
        length > INT_MAX ||
        fseek(file, 0, SEEK_SET) != 0)
        return 2;
    data = malloc((size_t)length);
    if (data == NULL || fread(data, 1, (size_t)length, file) != (size_t)length)
        return 2;
    fclose(file);

    document = xmlReadMemory(data, (int)length, NULL, NULL,
                             XML_PARSE_RECOVER | XML_PARSE_NOENT |
                             XML_PARSE_DTDLOAD | XML_PARSE_NONET);
    free(data);
    if (document == NULL)
        return 1;
    xmlFreeDoc(document);
    return 0;
}
C
library_dir="$check_dir/package/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)"
cc -I"$check_dir/dev/usr/include/libxml2" "$check_dir/repro.c" "$library_dir/libxml2.so.2" -Wl,-rpath,"$library_dir" -o "$check_dir/repro"
ldd "$check_dir/repro" | grep -F "$library_dir/libxml2.so.2"
ulimit -c 0
if timeout --signal=KILL 5s "$check_dir/repro" /tmp/xml-build/cve-2026-6653.xml >"$check_dir/output" 2>&1; then
    status=0
else
    status=$?
fi
case "$status" in
    0|1) ;;
    *)
        cat "$check_dir/output"
        echo "CVE-2026-6653 regression failed with exit $status" >&2
        exit 1
        ;;
esac
rm -rf "$check_dir"
rm -f /tmp/xml-build/cve-2026-6653.xml
XMLCVE
FROM worker AS sqlbuild
RUN set -e; apt-get -o APT::Update::Error-Mode=any update && apt-get install -y --no-install-recommends debhelper autoconf libtool automake pkgconf chrpath lynx libreadline-dev tcl8.6-dev libicu-dev
WORKDIR /tmp/sql-build
RUN set -e -u; \
    base=https://deb.debian.org/debian/pool/main/s/sqlite3/sqlite3_3.46.1; \
    curl -fsS "$base.orig.tar.xz" -o upstream.tar.xz; \
    curl -fsS "$base-7+deb13u2.debian.tar.xz" -o debian.tar.xz; \
    curl --proto '=https' --proto-redir '=https' -fsSL https://launchpad.net/ubuntu/+archive/primary/+sourcefiles/sqlite3/3.45.1-1ubuntu2.12/sqlite3_3.45.1-1ubuntu2.12.debian.tar.xz -o noble.tar.xz; \
    echo "d0cdd2ece271b29e7ce18095745d892517ee26d0f270065b3a25c2e9eb11639c  upstream.tar.xz" | sha256sum -c -; \
    echo "59d33bc436258603702bb051d645743ab03612b82f79e7c7d638c65127c21261  debian.tar.xz" | sha256sum -c -; \
    echo "f7eebde63597105d9b59bc5379796994835482455c0c7af136478026b11ad171  noble.tar.xz" | sha256sum -c -; \
    curl -fsS "$base.orig-www.tar.xz" -o www.tar.xz; \
    echo "648df41a8e532882b1905df45919aae4bafaf74c455f66bc86f1f52f45c8b8f0  www.tar.xz" | sha256sum -c -; \
    mkdir src; chown nobody:nogroup . src
USER nobody
RUN --network=none set -eu; \
    cd src; export HOME=/tmp; tar -xf ../upstream.tar.xz --strip-components=1; tar -xf ../debian.tar.xz; tar -xf ../www.tar.xz; \
    for id in 119373 119374 119379; do \
        file="CVE-2026-$id.patch"; tar -xf ../noble.tar.xz "debian/patches/$file"; \
        echo "$file" >> debian/patches/series; \
    done; \
    version=3.46.1-7+deb13u2; test "$(dpkg-parsechangelog -S Version)" = "$version"; \
    { printf 'sqlite3 (%s+apollo1) trixie; urgency=high\n\n  * Backport Noble FTS5 and Session security patches.\n\n -- Apollo Office <build@example.invalid>  Wed, 23 Dec 2026 00:00:00 +0000\n\n' "$version"; cat debian/changelog; } > changelog.new; \
    mv changelog.new debian/changelog; \
    dpkg-source --before-build .; \
    dpkg-buildpackage -B -j4 --no-sign
RUN --network=none set -eu; \
    cd src; export HOME=/tmp; \
    dpkg-source --before-build .; make -j4 testfixture USE_AMALGAMATION=1 OPTS="-DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_SESSION -DSQLITE_ENABLE_PREUPDATE_HOOK"; \
    check_suite() { \
        suite=$1; shift; \
        ./testfixture "$suite" > ../results || { cat ../results; exit 1; }; \
        cat ../results; grep -Eq '^0 errors out of [1-9][0-9]* tests' ../results; \
        for case_id in "$@"; do grep -Fx "$case_id... Ok" ../results; done; \
    }; \
    check_suite ext/fts5/test/fts5prefix2.test fts5prefix2-4-full-2 fts5prefix2-4-col-2 fts5prefix2-4-none-2; \
    check_suite ext/fts5/test/fts5corruptB.test fts5corruptB-4.1; \
    check_suite ext/session/sessioncorrupt.test sessioncorrupt-1.2
FROM worker AS xbuild
RUN set -e; apt-get -o APT::Update::Error-Mode=any update && apt-get install -y --no-install-recommends debhelper quilt libx11-doc xutils-dev xfonts-utils xmlto asciidoc xorg-sgml-doctools xsltproc w3m pkg-config zlib1g-dev
WORKDIR /tmp/x-build
RUN <<'XSOURCES'
set -eu
fetch() {
    curl --proto '=https' -fsS "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://deb.debian.org/debian/pool/main/libx/libx11/libx11_1.8.12-1.diff.gz libx11.diff.gz 2231b0ec8ce2eb380256b67eb30c05d90b0e92d75dd583c24e0bf640b3078977
fetch https://deb.debian.org/debian/pool/main/libx/libx11/libx11_1.8.12.orig.tar.gz libx11.orig.tar.gz 220fbcf54b6e4d8dc40076ff4ab87954358019982490b33c7802190b62d89ce1
fetch https://gitlab.freedesktop.org/xorg/lib/libx11/-/commit/6d4432b13c0b3b6a644c13de9c793a14db48d545.patch CVE-2026-88806.patch dd9ecf20d2ca40c7ec3d8cdf3727c729f9fae3b6cc010e9436f152ae7cd6da31
fetch https://deb.debian.org/debian/pool/main/libx/libxi/libxi_1.8.2-1.diff.gz libxi.diff.gz f7a6b01f918159bc19570470ee315ea32284ae88a9cde269954e5086537716f8
fetch https://deb.debian.org/debian/pool/main/libx/libxi/libxi_1.8.2.orig.tar.gz libxi.orig.tar.gz 5542daec66febfeb6f51d57abfa915826efe2e3af57534f4105b82240ea3188d
fetch https://gitlab.freedesktop.org/xorg/lib/libxi/-/commit/f7836d0a0f45e9e6c2c147c5dea4b6bc08231f2e.patch CVE-2026-109089.patch 8a3f3c375d0aee698399da35515f091b97d4a199cbced551fe6414e2aaf63015
fetch https://gitlab.freedesktop.org/xorg/lib/libxi/-/commit/4eb9f70b67034ace1abdf785fd8dcba7b6dc739d.patch CVE-2026-109090.patch ad4c8928d059c5f31d10771aed640534ef85c051e44ade08112318794c9dcf65
fetch https://deb.debian.org/debian/pool/main/libx/libxtst/libxtst_1.2.5-1.diff.gz libxtst.diff.gz e184a1eaf71546957de912fa69f73e35c8524689d8a84e328fef72e9273aac19
fetch https://deb.debian.org/debian/pool/main/libx/libxtst/libxtst_1.2.5.orig.tar.gz libxtst.orig.tar.gz 244ba6e1c5ffa44f1ba251affdfa984d55d99c94bb925a342657e5e7aaf6d39c
fetch https://gitlab.freedesktop.org/xorg/lib/libxtst/-/commit/b84737d8400db7f06293822838d0e1c374cf71c4.patch CVE-2026-94286.patch 351f3b043c4e0604fdb11c2d944e93c7b130301d9562ec2d27ad2e2a0fe8b27c
fetch https://deb.debian.org/debian/pool/main/libx/libxrender/libxrender_0.9.12-1.diff.gz libxrender.diff.gz c0d3e91a3aa474772c242dcbb997504dff4c28e177d9b7fbb70c50ce7bf56fc5
fetch https://deb.debian.org/debian/pool/main/libx/libxrender/libxrender_0.9.12.orig.tar.gz libxrender.orig.tar.gz 0fff64125819c02d1102b6236f3d7d861a07b5216d8eea336c3811d31494ecf7
fetch https://gitlab.freedesktop.org/xorg/lib/libxrender/-/commit/0564bce5446550c1b1681f3d8a933c20ea1455f7.patch CVE-2026-88807.patch 565e816e88ca223cebc6f833cfcfa63d20aaa22c8293d878bdd059910c4a66fc
fetch https://deb.debian.org/debian/pool/main/libf/libfontenc/libfontenc_1.1.8-1.diff.gz libfontenc.diff.gz 3061495a0800059dbca1295be18aaf22e342d2c11e2c2317ee0a8ea02ecae209
fetch https://deb.debian.org/debian/pool/main/libf/libfontenc/libfontenc_1.1.8.orig.tar.gz libfontenc.orig.tar.gz b55039f70959a1b2f02f4ec8db071e5170528d2c9180b30575dccf7510d7fb9f
fetch https://gitlab.freedesktop.org/xorg/lib/libfontenc/-/commit/5920c6ee144fffff84b62f5b479171f734f15316.patch CVE-2026-109908.patch 6439b171374dc4994a9d7fe1f019e93d226b10e7c1c9258bfe61a28da9da13e8
chown nobody:nogroup .
XSOURCES
USER nobody
RUN --network=none <<'XBUILD'
set -eu
export HOME=/tmp
build_lib() (
    name=$1
    version=$2
    shift 2
    mkdir "$name"
    cd "$name"
    tar -xf "../$name.orig.tar.gz" --strip-components=1
    gzip -dc "../$name.diff.gz" > ../packaging.diff
    patch --batch --forward --fuzz=0 -p1 < ../packaging.diff
    chmod +x debian/rules
    test "$(dpkg-parsechangelog -S Version)" = "$version"
    if [ "$name" = libfontenc ]; then
        test "$(dpkg-query -W -f='${source:Version}' libfontenc1)" = "$version"
        version=$(dpkg-query -W -f='${Version}' libfontenc1)
    fi
    for id; do
        patch --batch --forward --fuzz=0 -p1 < "../CVE-2026-$id.patch"
    done
    for id; do
        file=$(awk '/^\+\+\+ b\// {print substr($2,3)}' "../CVE-2026-$id.patch")
        test -f "$file"
        sha256sum "$file" >> patched.sha256
    done
    printf '%s (%s+apollo1) trixie; urgency=high\n\n  * X.Org security backports: %s.\n\n -- Apollo Office <build@example.invalid>  Wed, 23 Dec 2026 00:00:00 +0000\n\n' "$name" "$version" "$*" > changelog.new
    cat debian/changelog >> changelog.new
    mv changelog.new debian/changelog
    # Trixie's libXi can export the original GNU ld section boundaries.
    # Current linker scripts PROVIDE them only when referenced.
    if [ "$name" = libxi ]; then
        nm -D --defined-only --format=posix "/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)/libXi.so.6" > ../xi.exports
        for symbol in __bss_start _edata _end; do
            if grep -q "^$symbol " ../xi.exports; then
                export DEB_LDFLAGS_MAINT_APPEND="${DEB_LDFLAGS_MAINT_APPEND:-} -Wl,--undefined=$symbol"
            fi
        done
    fi
    dpkg-buildpackage -B -j4 --no-sign
    sha256sum --quiet -c patched.sha256
)
build_lib libx11 2:1.8.12-1 88806
build_lib libxi 2:1.8.2-1 109089 109090
build_lib libxtst 2:1.2.5-1 94286
build_lib libxrender 1:0.9.12-1 88807
build_lib libfontenc 1:1.1.8-1 109908
XBUILD
FROM worker AS xvfbbuild
WORKDIR /tmp/xserver
RUN <<'SERVER_SOURCES'
set -eu
fetch() {
    curl --proto '=https' -fsS "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://deb.debian.org/debian/pool/main/x/xorg-server/xorg-server_21.1.16-1.3+deb13u4.diff.gz xorg-server_21.1.16-1.3+deb13u4.diff.gz ad8b35823a0b82323ecdb3b3a6896d652106ed89ec927e49016c9eaefa35bf6b
fetch https://deb.debian.org/debian/pool/main/x/xorg-server/xorg-server_21.1.16.orig.tar.gz xorg-server_21.1.16.orig.tar.gz 59fa52b63f6f8747ee2c4716decb29ced249c4c574e2a18c96b7d3b1420f7fd9
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/c724006ee76fb002add50fcb4d97e8c96c279f09.patch CVE-2026-88812.patch 408b9e79be79c8eb345db437ffa02a52a66ea230c5de0e9be0becac0d81f28aa
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/9442a53c137bb9eb61336c6fd39627912d50cc8d.patch CVE-2026-93516.patch 1d110d82b0451356cd18b1c2cae71d8685b8b3ce892d78c32605dabd868461c4
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/00ce692c7f6ea1900888a2a24aecf6cba5544ae1.patch CVE-2026-93521.patch fc1f3ef5cee9e981910754629d139bd1d338817a6adc78fc3391abd7971484ab
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/aa56160fa213d8767e7da0c076b5c8242703313b.patch CVE-2026-93523.patch 6bc56c5b09a3467da69b8d9a368740abac22fd8b926c01a88e6cafa6be0ebf33
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/a4d7800f0f56469a082e3755bfa6b148c707075c.patch CVE-2026-109092.patch 0b6b7cb2e80b038dd0ee35da33ba79ac3b4d7654d9c6d0e3461da5c2cbba63c4
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/a59678e491a762e504829cac069cf37f4ccafe0d.patch CVE-2026-109094.patch 958133882a9604a670c1faad59e84c11e37dae3c2cb3ec018ce691d9cc3b625b
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/99e647e914d947a791e92253a071955a9703647a.patch CVE-2026-109095.patch ab54181256d3581555422aeb8dd66c7c96a45a93c675fcf6aa3edb8d9ad4363f
fetch https://gitlab.freedesktop.org/xorg/xserver/-/commit/1376ac1f0edad6bd44dc6db3b4e49370a60d8e2f.patch CVE-2026-109096.patch e6d987df2299e209b9613d4322e0ba42956192eb859581cadbee2f32037b75d2
mkdir src
chown nobody:nogroup . src
SERVER_SOURCES
USER nobody
RUN --network=none <<'SERVER_PATCHES'
set -eu
cd src
tar -xf ../xorg-server_21.1.16.orig.tar.gz --strip-components=1
gzip -dc ../xorg-server_21.1.16-1.3+deb13u4.diff.gz > ../packaging.diff
patch -s --batch --forward --fuzz=0 -p1 < ../packaging.diff
chmod +x debian/rules
version=2:21.1.16-1.3+deb13u4
test "$(dpkg-parsechangelog -S Version)" = "$version"
# Trixie's NV12 branch assigns both offsets and ends the switch.
# Adapt context lines only. Preserve every upstream addition and deletion.
sed -e '/^@@ -361,/,/^@@ -395,/s/offsets\[1\] = size;/offsets[1] = offsets[2] = size;/' \
    -e '/^@@ -395,/,$s/size \*= \*h;/size += tmp;/' ../CVE-2026-109095.patch > ../trixie.patch
grep '^[+-]' ../CVE-2026-109095.patch > ../upstream.changes
grep '^[+-]' ../trixie.patch > ../local.changes
cmp ../upstream.changes ../local.changes
for id in 88812 93516 93521 93523 109092 109094 109095 109096; do
    file="../CVE-2026-$id.patch"
    if [ "$id" = 109095 ]; then file=../trixie.patch; fi
    cp "$file" "debian/patches/CVE-2026-$id.patch"
    echo "CVE-2026-$id.patch" >> debian/patches/series
done
printf 'xorg-server (%s+apollo1) trixie; urgency=high\n\n  * Backport X.Org security fixes.\n\n -- Apollo Office <build@example.invalid>  Wed, 23 Dec 2026 00:00:00 +0000\n\n' "$version" > changelog.new
cat debian/changelog >> changelog.new
mv changelog.new debian/changelog
SERVER_PATCHES
USER root
RUN set -e; apt-get -o APT::Update::Error-Mode=any update && apt-get install -y --no-install-recommends fakeroot && apt-get build-dep -y --no-install-recommends ./src && install -d -m 1777 /tmp/.X11-unix
USER nobody
RUN --network=none <<'SERVER_BUILD'
set -eu
export HOME=/tmp
cd src
# Reproduce the full Debian series before comparing the actual build tree.
export QUILT_PATCHES=debian/patches QUILT_PATCH_OPTS=--fuzz=0
quilt push -a
test "$(grep -c 'if (size > INT_MAX)' glamor/glamor_xv.c)" -ge 4
sha256sum xkb/xkb.c dix/devices.c randr/rrproviderproperty.c Xi/xipassivegrab.c Xext/xvdisp.c Xext/xres.c glamor/glamor_xv.c > ../patched.sha256
quilt pop -a
dpkg-buildpackage -b -j4 --no-sign
sha256sum --quiet -c ../patched.sha256
(cd debian/build/main/test && ./tests)
SERVER_BUILD
FROM worker AS expatbuild
RUN set -e; apt-get -o APT::Update::Error-Mode=any update && apt-get install -y --no-install-recommends debhelper docbook-to-man docbook2x fakeroot
WORKDIR /tmp/expat
RUN <<'EXPAT_SOURCES'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://deb.debian.org/debian/pool/main/e/expat/expat_2.11.0.orig.tar.gz expat.orig.tar.gz 4b85df712560046e50a272887c0d558ad0c58528dd49fd40cae3630993d4e813
fetch https://deb.debian.org/debian/pool/main/e/expat/expat_2.11.0-2.debian.tar.xz expat.deb.tar.xz 977704c1bc582ad0aba847aa2c78afa50bb30e3f62172de3065798996ace6f67
fetch https://github.com/libexpat/libexpat/commit/ae1ada35c87169f48202ac37b007c27c92cc5a61.patch 1537.patch 55350bc82eeb09b0626bda68f590ebdeafc271b064b947e7cbd40e4924df2351
fetch https://github.com/libexpat/libexpat/commit/d6febd894fd9e1df62af203d16bd478f7e7e50b4.patch 1535.patch 35b59e599d77edd4954183c6a30d913f832e87f9bcfb93ce4ea0be5316dd3666
fetch https://github.com/libexpat/libexpat/commit/3d0b684cc3b4870d3c28ad5f61bc0b67b1f2e181.patch 1538.patch fd1ae28d5fc415fce1f77c1f96c8b0ec9aab3fff8a75261b7f64f3a6c03b195f
fetch https://github.com/libexpat/libexpat/commit/506dc1424afcfea4837f3b402aa9de0ce44e08b4.patch 1542.patch 10a92e36195823d64fa8b85967706063a30b1dcf48b85399ebe81722cde01129
fetch https://github.com/libexpat/libexpat/commit/c878885fe8fbee8b63ab2d7068be70c83cd7f1b4.patch 1545.patch 8bb91dbb2648a0d5ea22794d69b299f459041c525dfe9da042d4c10a9cd0f8e4
chown nobody:nogroup .
EXPAT_SOURCES
USER nobody
RUN --network=none <<'EXPAT_BUILD'
set -eu
export HOME=/tmp
mkdir /tmp/expat/src
cd /tmp/expat/src
tar -xf ../expat.orig.tar.gz --strip-components=1
tar -xf ../expat.deb.tar.xz
test "$(dpkg-parsechangelog -S Version)" = 2.11.0-2
dpkg-source --before-build .
for id in 1537 1535 1538 1542 1545; do
    patch --fuzz=0 --batch --forward -p1 < "../$id.patch"
done
printf 'expat (2.11.0-2~apollo1) trixie; urgency=high\n\n  * Rebuild for Trixie with upstream parser fixes.\n\n -- Apollo Office <build@example.invalid>  Wed, 23 Dec 2026 00:00:00 +0000\n\n' > changelog.new
cat debian/changelog >> changelog.new
mv changelog.new debian/changelog
dpkg-buildpackage -B -j4 --no-sign
for dir in src srcw; do
    echo "84196e94ba93cc9506fefe9bc5788c8075e23738f0de306b8f9c55935e3f8336  $dir/lib/xmlparse.c" | sha256sum -c -
done
EXPAT_BUILD
RUN --network=none <<'EXPAT_CHECK'
set -eu
export HOME=/tmp
cd /tmp/expat/src
# Upstream's C harness requires wchar_t for wide strings. Test both installed ABIs below.
make -C build -j4 check
build/tests/runtests --verbose > ../results
grep -E '^100%: Checks: [1-9][0-9]+, Failed: 0$' ../results
EXPAT_CHECK
# Debian Trixie's Python 3.13 source lacks these upstream fixes.
# Pin the source and patch hashes, then fail closed on source drift.
FROM worker AS pythonbuild
WORKDIR /tmp/python-build
RUN set -eu; \
    source_version=3.13.5-2+deb13u5; \
    test "$(dpkg-query -W -f='${Version}' libpython3.13-minimal)" = "$source_version"; \
    printf '%s\n' 'deb-src [signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] https://deb.debian.org/debian trixie main' > /etc/apt/sources.list.d/apollo-python-src.list; \
    apt-get -o APT::Update::Error-Mode=any update; \
    apt-get install -y --no-install-recommends dpkg-dev; \
    apt-get source "python3.13=$source_version"; \
    cd python3.13-3.13.5; \
    apt-get build-dep -y --no-install-recommends .
RUN <<'PYTHON_PATCHES'
set -eu
cd /tmp/python-build/python3.13-3.13.5
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL "$1" -o "$2"
    printf '%s  %s\n' "$3" "$2" | sha256sum -c -
}
fetch https://github.com/python/cpython/commit/f4e43ba525187282f2011da0e6ffc0d2b08d8062.patch ../python19553.patch 858c259bc5c99a471c688f91c0c5fd37f919d4465e09a6f3a147134696ff3b52
fetch https://github.com/python/cpython/commit/b8f23e307097552eaea2604383a12ab280520d0d.patch ../python82049.patch 42faef088a0f83fafebba1ad550fc0af0c902184c2eac52cd350eaca578444a5
fetch https://github.com/python/cpython/commit/7933f4bf7131aa4140750f9404f5de0aa2969ced.patch ../python15308.patch d8913b46e769704d0e810994909ee81c8af6aaa7230b79ff4c0d849fe1f305a4
fetch https://github.com/python/cpython/commit/61edc1ac064fc3245bd0c0ab8c197fef4c3e117f.patch ../python19445.patch 46e9ff78294c31e16464cc9330e98732e301929b34369fc58829616f88e79ab7
fetch https://github.com/python/cpython/commit/47c9d32583821997bb6bf11e6293a4e2d0d590c2.patch ../python7210.patch 6b9ec716041b4945d622cbf3b35d0a43ad11a6a2c7db4e4cb3b38f476f3adc2a
git apply --include=Lib/ssl.py ../python19553.patch
git apply --include=Lib/test/test_htmlparser.py ../python15308.patch
git apply --include=Lib/test/test_ssl.py --include=Modules/_ssl.c ../python19445.patch
git apply --include=Include/internal/pycore_pyhash.h --include=Modules/_elementtree.c --include=Modules/pyexpat.c ../python7210.patch
python3 - <<'PY'
from pathlib import Path

parser_path = Path("Lib/html/parser.py")
parser_source = parser_path.read_text(encoding="utf-8")
replacements = (
    (
        "        self.cdata_elem = None\n        super().reset()\n",
        "        self.cdata_elem = None\n"
        "        self._pending = []\n"
        "        self._pending_len = 0\n"
        "        self._parse_threshold = 1\n"
        "        super().reset()\n",
    ),
    (
        "        self.rawdata = self.rawdata + data\n        self.goahead(0)\n",
        "        # Accumulate input until the unprocessed buffer doubles, avoiding\n"
        "        # repeated concatenation and rescanning of incomplete constructs.\n"
        "        self._pending_len += len(data)\n"
        "        if self._pending_len < self._parse_threshold:\n"
        "            self._pending.append(data)\n"
        "        else:\n"
        "            if not self._pending:\n"
        "                self.rawdata += data\n"
        "            else:\n"
        "                self._pending.append(data)\n"
        "                self.rawdata += ''.join(self._pending)\n"
        "                self._pending.clear()\n"
        "            self._pending_len = 0\n"
        "            n = len(self.rawdata)\n"
        "            self.goahead(0)\n"
        "            if len(self.rawdata) < n:\n"
        "                self._parse_threshold = 1\n"
        "            else:\n"
        "                self._parse_threshold = len(self.rawdata)\n",
    ),
    (
        '    def close(self):\n        """Handle any buffered data."""\n'
        "        self.goahead(1)\n",
        '    def close(self):\n        """Handle any buffered data."""\n'
        "        if self._pending:\n"
        "            self.rawdata += ''.join(self._pending)\n"
        "            self._pending.clear()\n"
        "            self._pending_len = 0\n"
        "        self.goahead(1)\n",
    ),
)
for original, replacement in replacements:
    if parser_source.count(original) != 1:
        raise SystemExit("unexpected Debian HTMLParser source context")
    parser_source = parser_source.replace(original, replacement, 1)
parser_path.write_text(parser_source, encoding="utf-8")

header_path = Path("Include/pyexpat.h")
header = header_path.read_text(encoding="utf-8")
original = (
    "    XML_Bool (*SetReparseDeferralEnabled)(XML_Parser parser, XML_Bool enabled);\n"
    "    /* always add new stuff to the end! */"
)
replacement = (
    "    XML_Bool (*SetReparseDeferralEnabled)(XML_Parser parser, XML_Bool enabled);\n"
    "    /* might be NULL for expat < 2.8.0 */\n"
    "    XML_Bool (*SetHashSalt16Bytes)(\n"
    "        XML_Parser parser, const uint8_t entropy[16]);\n"
    "    /* always add new stuff to the end! */"
)
if header.count(original) != 1:
    raise SystemExit("unexpected Debian pyexpat C API context")
header_path.write_text(header.replace(original, replacement, 1), encoding="utf-8")
PY
grep -Fq 'def _check_sslobject_params' Lib/ssl.py
grep -Fq '+                    os.link(os.path.realpath(tarinfo._link_target), targetpath)' ../python82049.patch
grep -Fq 'self._parse_threshold = len(self.rawdata)' Lib/html/parser.py
grep -Fq 'def test_incremental_no_quadratic_complexity' Lib/test/test_htmlparser.py
grep -Fq 'def test_sni_callback_context_released_before_second_client_hello' Lib/test/test_ssl.py
grep -Fq 'SetHashSalt16Bytes' Include/pyexpat.h
grep -Fq 'XML_SetHashSalt16Bytes(self->itself, _Py_HashSecret.expat.hashsalt16)' Modules/pyexpat.c
python3 - <<'PY'
from pathlib import Path

path = Path("Lib/tarfile.py")
source = path.read_text(encoding="utf-8")
# Debian's surrounding tarfile fixes differ; preserve them and adapt this exact upstream change.
old = "                    os.link(tarinfo._link_target, targetpath)\n"
new = "                    os.link(os.path.realpath(tarinfo._link_target), targetpath)\n"
if source.count(old) != 1:
    raise SystemExit("unexpected Debian tarfile link implementation")
path.write_text(source.replace(old, new, 1), encoding="utf-8")
PY
grep -Fq 'os.link(os.path.realpath(tarinfo._link_target), targetpath)' Lib/tarfile.py
source_version=3.13.5-2+deb13u5
test "$(dpkg-parsechangelog -S Version)" = "$source_version"
{
    printf 'python3.13 (%s+apollo1) trixie; urgency=high\n\n  * Backport upstream fixes for CVE-2026-15308, CVE-2026-19445, CVE-2026-19553, CVE-2026-7210, and CVE-2026-82049.\n\n -- Apollo Office <build@example.invalid>  Fri, 25 Dec 2026 00:00:00 +0000\n\n' "$source_version"
    cat debian/changelog
} > changelog.new
mv changelog.new debian/changelog
dpkg-buildpackage -B -j"$(nproc)" --no-sign
PYTHON_PATCHES
# Debian 13's util-linux lacks these upstream fixes in stable.
# Pin both the source revision and every patch; fail closed on drift.
FROM worker AS utilbuild
WORKDIR /tmp/util-build
RUN set -eu; \
    source_version=2.41.5-0+deb13u1; \
    test "$(dpkg-query -W -f='${Version}' util-linux)" = "$source_version"; \
    printf '%s\n' 'deb-src [signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] https://deb.debian.org/debian trixie main' > /etc/apt/sources.list.d/apollo-util-linux-src.list; \
    apt-get -o APT::Update::Error-Mode=any update; \
    apt-get source "util-linux=$source_version"; \
    source_dir=$(find . -maxdepth 1 -type d -name 'util-linux-*' -print -quit); \
    test -n "$source_dir"; \
    cd "$source_dir"; \
    apt-get build-dep -y --no-install-recommends .
RUN <<'UTIL_PATCHES'
set -eu
cd /tmp/util-build/util-linux-2.41.5
mkdir -p debian/patches/apollo
while read -r name commit sha256; do
    patch_file="debian/patches/apollo/$name.patch"
    curl --proto '=https' --proto-redir '=https' -fsSL \
        "https://github.com/util-linux/util-linux/commit/$commit.patch" \
        -o "$patch_file"
    printf '%s  %s\n' "$sha256" "$patch_file" | sha256sum -c -
    patch --fuzz=0 --batch --forward -p1 < "$patch_file"
    printf 'apollo/%s.patch\n' "$name" >> debian/patches/series
done <<'PATCHES'
util76642 a15c00a9e545aa8b9cf6ec0f888ff6c7b3eaeedc 874e91ef452c086c94192eec0bf94b324a4e6c4b8f23bcc2e26fafe828edad91
util78408-close 485dbb67f1b6bb18e08b1b77f4aa2373ff3a705b 0b30248db96c77926ab9ad33474003bb1b13d652368dc754a84ac51ec61f7220
util78408-cloexec 43ec8a89f6c99130727084b3496a2ffd2b4200f0 cf12a53cd8bf86d729c14929ab00d589aa996b6479a42523c96cbbb5c1b817d1
util78410-openat 4cccf4edc256507734e3484cfaedf5980945c2fa 95a3ecfea9c019a7e68b86589f54cfdc6e5f938b9186d9e7a9cc7b10da96a9a3
util78410-build 339ff352b7b8b868367d2370ed077675326c3bca 1607163cdda39b21690445d31c0c4b5284d2238690bd7f990207e8c36d46bf56
util78410-mntopen 71ff1c94be2fd2577bf600accb5c6ad2782276ef 10da28197f417a69904370cc11135b8d4f5d1601ab0e2fe18f8e8e4d1246339a
util78410-source 9fcb98bf08d9119d07ba3a3c709b1a85e4a1bbcb 86dc6819c9465d829849734605cfe586404607fd7612f3f05ad5c829a33d0bb6
util78410-idmap 233cf7321e9d0fd2cea901d0a97e565c725640ad 6f98c72584bbc602869f663b4e1f1394cd45f8c086199241c3e2a4293f401b4e
util78410-include 79c2881c27a0b40889cd5433d9f125689826d1d2 ad095c0456e71636c2b9fd9c41fb24031ad5ab66dfac9e3fd6a9f40cfcecf0ab
util78410-constant ba905a1874959c70fd706aa7d49df61076864e0a 6203e5d3dc92f6113e8e37bb7f60b6f6c8ed47cb2e79d1a3b5134df964464497
PATCHES
version=2.41.5-0+deb13u1
test "$(dpkg-parsechangelog -S Version)" = "$version"
{
    printf 'util-linux (%s+apollo1) trixie; urgency=high\n\n  * Backport upstream fixes for CVE-2026-76642, CVE-2026-78408, and CVE-2026-78410.\n\n -- Apollo Office <build@example.invalid>  Fri, 25 Dec 2026 00:00:00 +0000\n\n' "$version"
    cat debian/changelog
} > changelog.new
mv changelog.new debian/changelog
dpkg-buildpackage -B -j"$(nproc)" --no-sign
UTIL_PATCHES
FROM worker
RUN --network=none --mount=type=bind,from=utilbuild,source=/tmp/util-build,target=/tmp/util-linux <<'UTIL_INSTALL'
set -eu
cd /tmp
libdir=/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)
symbol_snapshot() {
    for lib in libblkid.so.1 libmount.so.1 libsmartcols.so.1 libuuid.so.1 libfdisk.so.1 liblastlog2.so.2; do
        file="$libdir/$lib"
        if [ -e "$file" ]; then
            nm -D --defined-only "$file" | awk '{print $2,$3}' | LC_ALL=C sort > "${1}.${lib}"
        fi
    done
}
symbol_snapshot before
dpkg-query -W -f='${binary:Package} ${source:Package} ${db:Status-Abbrev}\n' \
    | awk '$2 == "util-linux" && $3 ~ /^ii/ { print $1 }' > installed-packages
test -s installed-packages
set --
while IFS= read -r package; do
    package_name=${package%%:*}
    old_version=$(dpkg-query -W -f='${Version}' "$package")
    package_arch=$(dpkg-query -W -f='${Architecture}' "$package")
    package_version=${old_version#*:}
    file="/tmp/util-linux/${package_name}_${package_version}+apollo1_${package_arch}.deb"
    test -f "$file"
    test "$(dpkg-deb -f "$file" Package)" = "$package_name"
    new_version=$(dpkg-deb -f "$file" Version)
    test "$new_version" = "${old_version}+apollo1"
    printf '%s %s\n' "$package" "$new_version" >> expected-packages
    set -- "$@" "$file"
done < installed-packages
test "$#" -gt 0
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"
apt-get check
while read -r package expected; do
    test "$(dpkg-query -W -f='${Version}' "$package")" = "$expected"
done < expected-packages
symbol_snapshot after
for lib in libblkid.so.1 libmount.so.1 libsmartcols.so.1 libuuid.so.1; do
    cmp "before.${lib}" "after.${lib}"
done
test "$(stat -c '%a:%u:%g' /usr/bin/mount)" = 4755:0:0
mount --version >/dev/null
UTIL_INSTALL
RUN --network=none --mount=type=tmpfs,target=/tmp/python-check --mount=type=bind,from=pythonbuild,source=/tmp/python-build,target=/tmp/python-build <<'PYTHON_INSTALL'
set -eu
cd /tmp/python-check
source_version=3.13.5-2+deb13u5
python_exports() {
    nm -D --defined-only "/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)/libpython3.13.so.1.0" > exports
    test -s exports
    awk 'NF != 3 { exit 1 } { print $2, $3 }' exports > names
    LC_ALL=C sort names > "$1"
}
python_exports before
dpkg-query -W -f='${binary:Package} ${source:Package} ${db:Status-Abbrev}\n' > inventory
awk '$2 == "python3.13" && $3 == "ii" { print $1 }' inventory > installed-packages
test -s installed-packages
set --
while IFS= read -r package; do
    package_name=${package%%:*}
    old_version=$(dpkg-query -W -f='${Version}' "$package")
    test "$old_version" = "$source_version"
    package_arch=$(dpkg-query -W -f='${Architecture}' "$package")
    file="/tmp/python-build/${package_name}_${source_version}+apollo1_${package_arch}.deb"
    test -f "$file"
    test "$(dpkg-deb -f "$file" Package)" = "$package_name"
    test "$(dpkg-deb -f "$file" Version)" = "${source_version}+apollo1"
    test "$(dpkg-deb -f "$file" Architecture)" = "$package_arch"
    set -- "$@" "$file"
done < installed-packages
test "$#" -gt 0
dpkg -i "$@"
apt-get check
while IFS= read -r package; do
    test "$(dpkg-query -W -f='${Status} ${Version}' "$package")" = "install ok installed ${source_version}+apollo1"
done < installed-packages
python_exports after
diff -u before after
test "$(python3.13 --version)" = 'Python 3.13.5'
PYTHON_INSTALL
RUN --network=none --mount=type=tmpfs,target=/tmp/graphics --mount=type=bind,from=xbuild,source=/tmp/x-build,target=/tmp/xlibs --mount=type=bind,from=xvfbbuild,source=/tmp/xserver,target=/tmp/xserver <<'XLIBS'
set -eu
cd /tmp/graphics
libdir=/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)
symbols() {
    for lib in libX11.so.6 libX11-xcb.so.1 libXi.so.6 libXtst.so.6 libXrender.so.1 libfontenc.so.1; do
        nm -D --defined-only "$libdir/$lib" > exports
        test -s exports
        awk -v lib="$lib" '{print lib,$2,$3}' exports >> "$1"
    done
    nm -D --defined-only /usr/bin/Xvfb > exports
    test -s exports
    awk '{print "Xvfb",$2,$3}' exports >> "$1"
    LC_ALL=C sort "$1" > "$1.sorted"
}
symbols before
set --
for pkg in libx11-6 libx11-xcb1 libx11-dev libxi6 libxi-dev libxtst6 libxtst-dev libxrender1 libxrender-dev libfontenc1 xserver-common xvfb; do
    version=$(dpkg-query -W -f='${Version}' "$pkg")
    case "$pkg" in
        xserver-common|xvfb) dir=/tmp/xserver ;;
        *) dir=/tmp/xlibs ;;
    esac
    package_arch=$(dpkg-query -W -f='${Architecture}' "$pkg")
    file="$dir/${pkg}_${version#*:}+apollo1_$package_arch.deb"
    test "$(dpkg-deb -f "$file" Architecture)" = "$package_arch"
    test "$(dpkg-deb -f "$file" Package)" = "$pkg"
    test "$(dpkg-deb -f "$file" Version)" = "$version+apollo1"
    echo "$pkg $version+apollo1" >> expected
    set -- "$@" "$file"
done
dpkg -i "$@"
apt-get check
while read -r pkg version; do
    test "$(dpkg-query -W -f='${Version}' "$pkg")" = "$version"
done < expected
symbols after
diff -u before.sorted after.sorted
XLIBS
RUN --network=none --mount=type=tmpfs,target=/tmp/expat-check --mount=type=bind,from=expatbuild,source=/tmp/expat,target=/tmp/expat <<'EXPAT_INSTALL'
set -eu
cd /tmp/expat-check
libdir=/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)
exports() {
    for lib in libexpat libexpatw; do
        nm -D --defined-only "$libdir/$lib.so.1" > symbols
        test -s symbols
        awk -v lib="$lib" '{print lib,$2,$3}' symbols >> "$1"
    done
    LC_ALL=C sort "$1" > "$1.sorted"
}
old=2.9.0-1~deb13u1
new=2.11.0-2~apollo1
set --
for pkg in libexpat1 libexpat1-dev; do
    test "$(dpkg-query -W -f='${Version}' "$pkg")" = "$old"
    file="/tmp/expat/${pkg}_${new}_$(dpkg --print-architecture).deb"
    test "$(dpkg-deb -f "$file" Package)" = "$pkg"
    test "$(dpkg-deb -f "$file" Version)" = "$new"
    set -- "$@" "$file"
done
exports expected
# Debian 2.11 adds exactly these three entry points to each ABI.
for lib in libexpat libexpatw; do
    for func in XML_GetBuffer64 XML_Parse64 XML_ParseBuffer64; do
        echo "$lib T $func" >> expected
    done
done
LC_ALL=C sort expected > expected.sorted
dpkg -i "$@"
apt-get check
for pkg in libexpat1 libexpat1-dev; do
    test "$(dpkg-query -W -f='${Version}' "$pkg")" = "$new"
done
exports actual
diff -u expected.sorted actual.sorted
cat > probe.c <<'C'
#include <expat.h>
#include <string.h>
#include <stdlib.h>

static void XMLCALL text(void *ctx, const XML_Char *data, int count) {
    if (count != 1 || data[0] != 'x') abort();
    (*(int *)ctx)++;
}

int main(void) {
    XML_Parser p = XML_ParserCreate(NULL);
    if (!p || strcmp(XML_ExpatVersion(), "expat_2.11.0")) return 1;
    const char doc[] = "<r>x</r>";
    int seen = 0;
    XML_SetUserData(p, &seen);
    XML_SetCharacterDataHandler(p, text);
    if (XML_Parse(p, doc, sizeof(doc)-1, 1) != XML_STATUS_OK || seen != 1) return 2;
    if (!XML_ParserReset(p, NULL)) return 3;
    if (XML_Parse64(p, "<r>", 3, XML_TRUE) != XML_STATUS_ERROR) return 4;
    if (!XML_ParserReset(p, NULL)) return 5;
    void *buf = XML_GetBuffer64(p, sizeof(doc)-1);
    if (!buf) return 6;
    memcpy(buf, doc, sizeof(doc)-1);
    if (XML_ParseBuffer64(p, sizeof(doc)-1, XML_TRUE) != XML_STATUS_OK || seen != 1) return 7;
    XML_ParserFree(p);
    return 0;
}
C
cc -Wall -Werror probe.c -lexpat -o narrow
cc -Wall -Werror -DXML_UNICODE probe.c -lexpatw -o wide
./narrow
./wide
python3 - <<'PY'
import pyexpat
import xml.etree.ElementTree as ET
if pyexpat.version_info != (2, 11, 0) or ET.fromstring("<root>ok</root>").text != "ok":
    raise RuntimeError("Python Expat integration failed")
PY
EXPAT_INSTALL
RUN --network=none --mount=type=tmpfs,target=/tmp <<'XSMOKE'
set -eu
cd /tmp
install -d -m 1777 /tmp/.X11-unix
cat > probe.c <<'C'
#include <X11/XKBlib.h>
#include <X11/extensions/XInput2.h>
#include <X11/extensions/Xrender.h>
#include <X11/extensions/XTest.h>
#include <X11/extensions/record.h>
int main(void) {
    Display *d = XOpenDisplay(NULL);
    int major = 2, minor = 0, event, error;
    if (!d || XIQueryVersion(d, &major, &minor) != Success) return 1;
    if (!XRenderQueryFormats(d) || !XTestQueryExtension(d, &event, &error, &major, &minor)) return 2;
    if (!XRecordQueryVersion(d, &major, &minor)) return 3;
    XkbDescPtr map = XkbGetMap(d, XkbAllMapComponentsMask, XkbUseCoreKbd);
    if (!map) return 4;
    XkbFreeKeyboard(map, XkbAllComponentsMask, True);
    XCloseDisplay(d);
    return 0;
}
C
runuser -u nobody -- cc -Wall -Werror probe.c -o probe -lXi -lXrender -lXtst -lX11
runuser -u nobody -- python3 - <<'PY'
import os
import subprocess

with subprocess.Popen(["Xvfb", "-displayfd", "1", "-nolisten", "tcp"], stdout=subprocess.PIPE) as server:
    try:
        display = server.stdout.readline().strip()
        if not display.isdigit():
            raise RuntimeError("Xvfb did not start")
        subprocess.run(["./probe"], env={**os.environ, "DISPLAY": ":" + display.decode()}, check=True, timeout=15)
    finally:
        server.terminate()
PY
XSMOKE
RUN --network=none --mount=type=tmpfs,target=/tmp/abi --mount=type=bind,from=xmlbuild,source=/tmp/xml-build,target=/tmp/xml --mount=type=bind,from=sqlbuild,source=/tmp/sql-build,target=/tmp/sql set -eu; \
    cd /tmp/abi; \
    install_checked() { \
        package=$1; version=$2; library="/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)/$3"; \
        test "$(dpkg-query -W -f='${Version}' "$package")" = "$version"; \
        nm -D --defined-only "$library" > before; \
        dpkg -i "/tmp/$4/${package}_${version}+apollo1_$(dpkg --print-architecture).deb"; \
        test "$(dpkg-query -W -f='${Version}' "$package")" = "$version+apollo1"; \
        nm -D --defined-only "$library" > after; \
        for name in before after; do \
            awk '{print $2,$3}' "$name" > "$name.names"; \
            LC_ALL=C sort "$name.names" > "$name.sorted"; \
        done; \
        test -s before.sorted; cmp before.sorted after.sorted; \
    }; \
    install_checked libxml2 2.12.7+dfsg+really2.9.14-2.1+deb13u3 libxml2.so.2 xml; \
    install_checked libsqlite3-0 3.46.1-7+deb13u2 libsqlite3.so.0 sql; \
    apt-get check
RUN --network=none --mount=type=tmpfs,target=/tmp/sql-check python3 - <<'PY'
import sqlite3

path = "/tmp/sql-check/probe.db"
db = sqlite3.connect(path)
if db.execute("pragma journal_mode=wal").fetchone() != ("wal",):
    raise RuntimeError("WAL unavailable")
if db.execute("select sqlite_compileoption_used('ENABLE_SESSION')").fetchone() != (1,):
    raise RuntimeError("Session unavailable")
db.execute("create virtual table docs using fts5(body, detail=none)")
db.executemany("insert into docs values (?)", [("alpha",)] * 55)
db.execute("insert into docs(rowid,body) values (?,?)", (-(2**63), "abc"))
db.commit()
db.execute("delete from docs")
db.rollback()
db.close()
db = sqlite3.connect(path)
if db.execute("select count(*) from docs where docs match ?", ("a*",)).fetchone() != (56,):
    raise RuntimeError("FTS5 prefix or rollback failed")
db.close()
PY

RUN --network=none --mount=type=tmpfs,target=/tmp/xml-check set -eu; \
    cd /tmp/xml-check; \
    wayland-scanner client-header /usr/share/wayland/wayland.xml client.h; test -s client.h; \
    cmake -E tar cf check.tar client.h; cmake -E tar tf check.tar > files; grep -Fx client.h files; \
    printf 'int main(void){return 0;}' | clang -x c - -o test; \
    mkdir -p mime/packages; cp /usr/share/mime/packages/freedesktop.org.xml mime/packages/; \
    XDG_DATA_HOME="$PWD" update-mime-database mime; test -s mime/mime.cache

# Keep the compiler chain used by worker jobs, but remove Debian package-build tooling used only above.
RUN set -eu; \
    apt-mark manual bzip2 gcc g++ make libc6-dev; \
    apt-get purge -y build-essential dpkg-dev; \
    apt-get autoremove --purge -y; \
    apt-get check; \
    for tool in git cargo rustc node npm python3 gcc g++ make cmake clang bzip2; do command -v "$tool" >/dev/null; done; \
    test ! -x /usr/bin/dpkg-buildpackage; \
    test ! -x /usr/bin/dpkg-source; \
    test ! -e /usr/bin/ssh; \
    test ! -e /usr/bin/wget; \
    apt-get clean; \
    rm -rf /var/lib/apt/lists/*
