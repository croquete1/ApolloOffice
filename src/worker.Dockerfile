# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS sdk
RUN rustup component add rustfmt clippy && rustup target add wasm32-unknown-unknown
RUN --network=none chmod -R go-w /usr/local/cargo
FROM sdk AS xdosdk
RUN apt-get -o APT::Update::Error-Mode=any update && apt-get upgrade -y --no-install-recommends && apt-get install -y --no-install-recommends libxdo-dev && apt-get download libxdo-dev libxdo3
RUN --network=none <<'XDO'
set -eu
dest=/xdo
mkdir -p "$dest/var/lib/dpkg" "$dest/etc"
cp -L /etc/debian_version "$dest/etc/debian_version"
cp -L /etc/os-release "$dest/etc/os-release"
for pkg in libxdo3 libxdo-dev; do
    dpkg-query -s "$pkg" >> "$dest/var/lib/dpkg/status"
    echo >> "$dest/var/lib/dpkg/status"
    set -- "${pkg}"_*.deb
    test "$#" -eq 1
    test "$(dpkg-deb -f "$1" Version)" = "$(dpkg-query -W -f='${Version}' "$pkg")"
    dpkg-deb -x "$1" "$dest"
done
test -s "$dest/usr/include/xdo.h"
XDO
FROM cgr.dev/chainguard/wolfi-base@sha256:0832f44406b8c9adac5783a829e2cae1daa7a7f32f56e61135f13151995385fc AS worker
RUN apk upgrade --no-cache && apk add --no-cache build-base git bash coreutils grep sed findutils file patch pkgconf openssl openssl-dev clang-20 cmake curl ca-certificates procps xz unzip python-3.13 python-3.13-dev py3.13-pip alsa-lib-dev fontconfig-dev freetype-dev gtk-3-dev wayland-dev libx11-dev libxcursor-dev libxi-dev libxkbcommon-dev libxrandr-dev libudev-dev xvfb-run libxtst-dev mesa-dev mesa-gl mesa-egl mesa-libgallium vulkan-loader-dev bzip2 gnutar gzip diffutils util-linux libxinerama-dev expat-dev py3.13-pytest py3.13-pytest-bin wayland-protocols-dev su-exec xkeyboard-config xkbcomp
ENV CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
COPY --from=sdk /usr/local/cargo/ /usr/local/cargo/
COPY --from=xdosdk /xdo/ /opt/apollo-xdo/
RUN --network=none <<'XDO_ABI'
set -eu
ln -s /opt/apollo-xdo/usr/include/xdo.h /usr/include/xdo.h
for lib in /opt/apollo-xdo/usr/lib/*/libxdo.so*; do test -e "$lib"; ln -s "$lib" /usr/lib/; done
printf '%s\n' '#include <xdo.h>' 'int main(void){ xdo_t *x=xdo_new(NULL); if (!x) return 1; xdo_free(x); return 0; }' >/tmp/test.c
cc -Wall -Werror /tmp/test.c -o /tmp/probe -lxdo
su-exec nobody xvfb-run -a /tmp/probe
rm /tmp/test.c /tmp/probe
XDO_ABI
FROM worker AS backports
COPY --from=sdk /usr/local/rustup/ /usr/local/rustup/
RUN apk add --no-cache tcl-dev readline-dev autoconf meson ninja dbus-dev font-util-dev freetype-dev \
    libdrm-dev libepoxy-dev libfontenc-dev libpciaccess-dev libxau-dev libxcvt-dev libxdmcp-dev \
    libxext-dev libxfixes-dev libxfont-dev libxkbfile-dev libxshmfence-dev libxxf86vm-dev \
    mesa-gbm mesa-glx pixman-dev systemd-dev xtrans-dev zlib-dev
RUN install -d -o 65534 -g 65534 /tmp/backport
USER 65534:65534
WORKDIR /tmp/backport
FROM backports AS sqlbuild
RUN <<'SQL_SOURCE'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://www.sqlite.org/2026/sqlite-src-3550000.zip sql.zip 253298b330bb5c78035db3334610b7aad3f03f92f6079a667ab22d58e3c91a8f
fetch https://github.com/sqlite/sqlite/commit/3504ed01978e059f6cdc1610d91e6ce77b59cd2b.patch 152923.patch 4830e2ce627094be922e9f6ecb76eebd2bfa0cd7b380bb9082512959c3e95cce
fetch https://github.com/sqlite/sqlite/commit/028c36f0c9d947aae67fe00aa37b7464c6596d7a.patch 154741.patch e3b32a94be1f904b073bf45bd0dbac19dab23658bd010dc464d67e19dced9efb
fetch https://github.com/sqlite/sqlite/commit/2e21a28e8d6f579abceae3e995797a866e83356e.patch 154740.patch 104d79ae121b5c9736413ecf684a8fbcd7ac81f7969617983434aeb9f69cc1c0
fetch https://github.com/sqlite/sqlite/commit/2f98790dd224128726c92a5771334d50fbab5f3a.patch 154739.patch 0a0e696633ed80f934a94b218636d4f70d02eb590c64a2601f0621007e4aa126
fetch https://github.com/sqlite/sqlite/commit/152da2a6123ffc311ffdf24a843fe0f3360a43c0.patch sql-152da2a6.patch 5d829aa64862b16cd30631b2ecae5243515742ee7491af423df654412dc89dc3
fetch https://github.com/sqlite/sqlite/commit/16f67c7617d001c700c2d21720dd835aeca9239c.patch sql-16f67c76.patch 48ae7003a9165176f90a968be0ac385c9d143d5117a3415f5871e4b757eec44a
fetch https://github.com/sqlite/sqlite/commit/64d79a5962b8ab0dbc77526a41efdc3002c740b6.patch sql-64d79a59.patch 2a4dbe9a39435fb23400dbd83fb1e37953dfe7287452bbde452c293968fcfddb
fetch https://github.com/sqlite/sqlite/commit/723151117e7e5a70bdfdcf39fa69b738d90d78dc.patch sql-72315111.patch 490b401dda1724f10636362c06f1b2a18e763804e3050849ef0818fc12190129
fetch https://github.com/sqlite/sqlite/commit/7e4e637d658a814dd8d5f3d0aa7a52d422428d45.patch sql-7e4e637d.patch eac72644223dd407b8610862cb7d45a7bd66fd1809762e040a968009d80ee149
fetch https://github.com/sqlite/sqlite/commit/9191c5ff8636ffec6551f95038c2975f102153c0.patch sql-9191c5ff.patch 2b8a416fb8b7161e41a938ca06d777fa08f6764fcfc0a9cc56fb8b762ae3ee68
fetch https://github.com/sqlite/sqlite/commit/a15b130777d681d6c5c4667282cc16cc1190ae36.patch sql-a15b1307.patch 71c0fb95364b6d4105da06a99e634e9077233d4828e9fe224ce7fa5a3453b1e5
fetch https://github.com/sqlite/sqlite/commit/ba0c2b9d4a8f3a74f72b5b6ba05bfc3b711740ed.patch sql-ba0c2b9d.patch 8c8d21165c63f22890c2c5e54907fd8d9f1fffbea5da35777948ca2069b5b639
fetch https://github.com/sqlite/sqlite/commit/e11b6757431909b93c13ba7b7787669251cf0a35.patch sql-e11b6757.patch 9c812337be3f1064434fa410d861e87d78ce400a34472aebd883b3a41eaa1a8f
fetch https://github.com/sqlite/sqlite/commit/ef6e3bae4ef5aa837eb6a0eee60c2a570c1bfe78.patch sql-ef6e3bae.patch 6943d501ffd58b7ba814f1eb0fc9d2ed1bfe6c6ff6e138620499473d6246441c
fetch https://github.com/sqlite/sqlite/commit/f9cbbafe7690782bd10369169e0576fbdc771180.patch sql-f9cbbafe.patch 67590ed435cbaa0acc49bc6c4543d0e26af18e646a6e7b1eaa53417e8e270dd7
SQL_SOURCE
RUN --network=none <<'SQL_BUILD'
set -eu
export HOME=/tmp
export CFLAGS='-O2 -D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection -fPIC'
export CXXFLAGS="$CFLAGS -fno-semantic-interposition"
export LDFLAGS='-Wl,-z,now,-z,relro'
export TCL_LIBRARY=/usr/library
unzip -q sql.zip
cd sqlite-src-3550000
# Keep the release manifest. Patched builds carry SQLite's "alt" marker.
# Take the complete dependent FTS5 series and the Unix lock fix. Exclude
# Fossil metadata and the general fuzzer's unrelated rolling corpus.
for id in sql-f9cbbafe 152923 sql-ef6e3bae sql-64d79a59 154741 154740 154739 sql-16f67c76 sql-a15b1307 sql-ba0c2b9d sql-152da2a6 sql-9191c5ff sql-e11b6757 sql-7e4e637d sql-72315111; do
    git apply --include='ext/fts5/**' --include='ext/rtree/**' --include='src/**' --include='test/c/**' "../$id.patch"
done
echo "7747fe90398bf6c472e45df6d20eacd50cb6826540a37dc1cc2c12ba07c28639  ext/fts5/fts5_main.c" | sha256sum -c -
echo "2c566521279609d97eebff23d386eee4b422253d5a1451a30535488bd216405c  src/os_unix.c" | sha256sum -c -
echo "e00aed442fa8977bae5706fdc1e824d7e81c5e2d257e1f41da515a35bbed1140  src/vdbeapi.c" | sha256sum -c -
export CFLAGS="$CFLAGS -DSQLITE_ENABLE_FTS4 -DSQLITE_ENABLE_FTS3_PARENTHESIS \
    -DSQLITE_ENABLE_FTS3 -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_COLUMN_METADATA \
    -DSQLITE_SECURE_DELETE -DSQLITE_ENABLE_UNLOCK_NOTIFY -DSQLITE_ENABLE_RTREE \
    -DSQLITE_ENABLE_GEOPOLY -DSQLITE_USE_URI -DSQLITE_ENABLE_DBSTAT_VTAB \
    -DSQLITE_MAX_VARIABLE_NUMBER=250000 -DSQLITE_ENABLE_SESSION -DSQLITE_ENABLE_PREUPDATE_HOOK"
./configure --prefix=/usr --soname=legacy --enable-threadsafe --enable-readline --enable-static --enable-load-extension --enable-fts3
make -j 3
SQL_BUILD
RUN --network=none <<'SQL_INSTALL'
set -eu
export HOME=/tmp TCL_LIBRARY=/usr/library
cd sqlite-src-3550000
mkdir -p /tmp/backport/out/usr/library
make tclextension-install DESTDIR=/tmp/backport/out
make install DESTDIR=/tmp/backport/out
SQL_INSTALL
FROM backports AS nodebuild
RUN <<'NODE_SOURCE'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://nodejs.org/dist/v24.24.0/node-v24.24.0.tar.xz node.tar.xz 8ee4652b61182ed3770d20d2d2e3ac9cdab571328ebd3f0289359ae2392fbbdd
fetch https://github.com/unicode-org/icu/commit/589ae9b8ee24409c0658d46c892830c5c2c89c52.patch icu.patch f153e471e602d51a67d622d7c3622be4de8ee9c7d00da66327f818268e82f56a
NODE_SOURCE
RUN --network=none --mount=type=bind,from=sqlbuild,source=/tmp/backport/sqlite-src-3550000,target=/inputs/sqlite <<'NODE_CONFIGURE'
set -eu
export HOME=/tmp
tar -xJf node.tar.xz
cd node-v24.24.0
for f in sqlite3.c sqlite3.h sqlite3ext.h; do test -f "/inputs/sqlite/$f"; cp "/inputs/sqlite/$f" "deps/sqlite/$f"; done
echo "977bb7892e0505259c3b74e79f8c4a5c5509a509fbdda431f5366cb9b268f486  deps/sqlite/sqlite3.c" | sha256sum -c -
echo "b00b82e9c27064a210be321f4660ed9ed24d9833839186c41dc2454414a77b4e  deps/sqlite/sqlite3.h" | sha256sum -c -
echo "48963abfefb41ac329ef9d706acb5eadba952a99a748285c9ded6b5e0942721b  deps/sqlite/sqlite3ext.h" | sha256sum -c -
sed '/^diff --git a\/icu4c\/source\/test\//,$d' ../icu.patch > icu-common.patch
cd deps/icu-small
patch --dry-run --fuzz=0 --forward --batch -p2 < ../../icu-common.patch
patch --fuzz=0 --forward --batch -p2 < ../../icu-common.patch
echo "6b104956d0fa7e12a0e61214a6d0f1cde0599b35e4e79dbba432f3c055d969ae  source/common/ucnv.cpp" | sha256sum -c -
echo "ebe01b04add610f4a429b8444d8ad98904f280e2070e591fb739b246a3f99df6  source/common/ucnv_cnv.h" | sha256sum -c -
echo "503f922c39f37560f6f4768ab42689f3e78602734136322a050681deca368ac8  source/common/ucnv_ct.cpp" | sha256sum -c -
cd ../..
export CC=clang CXX=clang++
export CFLAGS='-O2 -D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection -fPIC'
export CXXFLAGS="$CFLAGS"
export LDFLAGS='-Wl,-z,now,-z,relro'
./configure --ninja --with-intl=full-icu --prefix=/usr/local
test -s out/Release/build.ninja
NODE_CONFIGURE
RUN --network=none <<'NODE_COMPILE'
set -eu
export HOME=/tmp CC=clang CXX=clang++
cd node-v24.24.0
ninja -C out/Release -j 4 node
test "$(out/Release/node --version)" = v24.24.0
NODE_COMPILE

# Build the two native command-line tools from verified source. Both embed
# their dependency inventory. Build scripts and tests run only without network.
FROM backports AS rusttools
ENV HOME=/tmp/backport CARGO_HOME=/tmp/backport/cargo RUSTUP_TOOLCHAIN=1.100.1 \
    CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0 GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
# Pinned fnm source. Only a temporary 618 response permits one cache refresh.
RUN set -eu; \
    asset=d2555b46362ad8888213b76822631561371ce199; \
    checksum=d0ba7699d80ae7c8cb61815e9d5501a5a8a92642f1d6b7be4e853b7f01787da6; \
    url="https://codeload.github.com/Schniz/fnm/tar.gz/$asset"; \
    if http=$(curl --fail --proto '=https' --max-filesize 8388608 --retry 3 --retry-max-time 120 --connect-timeout 10 --max-time 60 --silent --show-error --write-out '%{http_code}' "$url" -o /tmp/fnm.part); then :; \
    else rc=$?; \
      if [ "$rc" = 22 ] && [ "$http" = 618 ]; then \
        rm -f /tmp/fnm.part; \
        echo 'APOLLO_FNM_REFRESH_618' >&2; \
        if http=$(curl --fail --proto '=https' --max-filesize 8388608 --silent --show-error --connect-timeout 10 --max-time 60 --header 'Cache-Control: no-cache' --write-out '%{http_code}' "$url?apollo_refresh=$(date +%s%N)" -o /tmp/fnm.part); then rc=0; else rc=$?; fi; \
      fi; \
      if [ "$rc" != 0 ]; then printf 'APOLLO_FNM_DOWNLOAD_FAILED curl=%s http=%s\n' "$rc" "$http" >&2; exit "$rc"; fi; \
    fi; \
    if ! echo "$checksum  /tmp/fnm.part" | sha256sum --check --status; then echo 'APOLLO_FNM_CHECKSUM_FAILED' >&2; exit 1; fi; \
    mv /tmp/fnm.part /tmp/fnm-source.tgz
# End of fnm download.
RUN <<'RUST_SOURCES'
set -eu
fetch() {
    curl --proto '=https' -fsS --connect-timeout 15 --max-time 180 --retry 3 --max-filesize 67108864 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://static.crates.io/crates/cargo-auditable/cargo-auditable-0.7.8.crate auditable.tgz fb53604bb3adb21bf08e2ba8277a9b6aa33e3d67345adf53f9889a71b3978cf2
fetch https://codeload.github.com/pnpm/pnpm/tar.gz/ba4752a02a0f2d7a7f28dc3faa09b410ba2706ad pnpm.tgz 2f9bfbc6bf1c8379ea2dd1e5c3f55fc5846bb7e94af0a06c12ed42027b9f2d13
fetch https://codeload.github.com/cloudflare/azul/tar.gz/94329fb93ca7cee167a7e58d067b634b764b7269 azul.tgz dd390ca08cb030872a732475ac1441d95ce6e95244f1a16e5c2c81fef1824c6d
RUST_SOURCES
COPY --chown=65534:65534 auditable.lock ./auditable.lock
COPY --chown=65534:65534 fnm.lock ./fnm.lock
COPY --chown=65534:65534 fnm.patch ./fnm.patch
COPY --chown=65534:65534 pnpm.patch ./pnpm.patch
RUN --network=none <<'RUST_PREPARE'
set -eu
echo '61b66cc0ade031493d3253ffa9254956e02baf3c42a35633fbdbc5ad233343c2  auditable.lock' | sha256sum -c -
echo 'f5f65f6b0ff4032c64950e1bbacfbd208af50a809b024efa76d2c16002ccb8af  fnm.lock' | sha256sum -c -
echo '60a6e703b4932536961ba0ffac159b477215ebee2c3c737dbfd539cc2886d811  fnm.patch' | sha256sum -c -
echo 'ce9fe31bd9aa762864427a8332cf22cda1e98b2e6abaaae90981dc6bbe3eca09  pnpm.patch' | sha256sum -c -
for file in /tmp/fnm-source.tgz auditable.tgz pnpm.tgz azul.tgz; do
    tar -xzf "$file" --no-same-owner
done
mv pnpm-ba4752a02a0f2d7a7f28dc3faa09b410ba2706ad pnpm
echo '3fafff1fea6ad1a3edea935a053f4da04c77b45febeb7bbe148665361ed7ef66  pnpm/Cargo.lock' | sha256sum -c -
echo 'adb00a7fd90d1c83a6f89fff250ab28c364d4af2bcaf0e2e612587c64d1d3eda  fnm-d2555b46362ad8888213b76822631561371ce199/Cargo.lock' | sha256sum -c -
echo '4c0bc0d769e2cf1adc3b4abc038cbb2bb2e732e071ed3ab3778af559ff7911c0  cargo-auditable-0.7.8/Cargo.lock' | sha256sum -c -
patch --dry-run --fuzz=0 --forward --batch -p1 < fnm.patch
patch --fuzz=0 --forward --batch -p1 < fnm.patch
mv fnm-d2555b46362ad8888213b76822631561371ce199 fnm
cp fnm.lock fnm/Cargo.lock
cp auditable.lock cargo-auditable-0.7.8/Cargo.lock
RUST_PREPARE
RUN <<'RUST_FETCH'
set -eu
target=$(rustc --print host-tuple)
for dir in cargo-auditable-0.7.8 fnm pnpm; do
    cargo fetch --target "$target" --manifest-path "$dir/Cargo.toml" --locked
done
RUST_FETCH
RUN --network=none <<'RUST_COMPILE'
set -eu
patch --dry-run --fuzz=0 --forward --batch -p1 < pnpm.patch
patch --fuzz=0 --forward --batch -p1 < pnpm.patch
export CARGO_TARGET_DIR=/tmp/backport/build
(cd pnpm && cargo tree --offline -p pnpm-cli -e normal,build --target "$(rustc --print host-tuple)" >/dev/null)
echo 'eacc3b32b822aaecf8574ffa3fa3bb127ffb43ae33050355cc396f1b7aaade2b  pnpm/Cargo.lock' | sha256sum -c -
cargo build --manifest-path cargo-auditable-0.7.8/Cargo.toml --release --frozen -j 2
export PATH="$CARGO_TARGET_DIR/release:$PATH"
export LIBSQLITE3_SYS_USE_PKG_CONFIG=1 CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=8
cargo auditable build --frozen --release --manifest-path fnm/Cargo.toml --bin fnm -j 2
cd pnpm
cargo test --frozen -j 2 -p pnpm-release-record -p pnpm-transparency-log
cargo auditable build --frozen --release -p pnpm-cli --bin pnpm -j 2
cd ..
for exe in fnm pnpm; do
    install -m 755 "$CARGO_TARGET_DIR/release/$exe" "./$exe-built"
    readelf -SW "$exe-built" | grep -F '.dep-v0 '
done
readelf -d pnpm-built | grep -F 'Shared library: [libsqlite3.so.0]'
test "$(./fnm-built --version)" = 'fnm 1.39.0'
test "$(./pnpm-built --version)" = 12.31.0
install -D -m 755 "$CARGO_TARGET_DIR/release/cargo-auditable" ./auditbin/cargo-auditable
rm -rf /tmp/backport/build
RUST_COMPILE
# Ship a Cargo built from the same Rust release commit. The stock binary
# embeds SQLite 3.53.2 and libcurl, independently of the APKs in the worker.
FROM rusttools AS cargobuild
USER root
RUN apk add --no-cache curl-dev
USER 65534:65534
RUN <<'CARGO_SOURCES'
set -eu
fetch() {
    curl --proto '=https' -fsS --connect-timeout 15 --max-time 180 --retry 3 --max-filesize 33554432 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://codeload.github.com/rust-lang/cargo/tar.gz/3acc79c0c841844675bc53a605922dbfc441e750 cargo.tgz f2893d0562f9445fb2510f84ead290919f80b978e38432d91615b70f5033bf41
CARGO_SOURCES
COPY --chown=65534:65534 cargo.lock ./cargo.lock
COPY --chown=65534:65534 cargo.patch ./cargo.patch
RUN --network=none <<'CARGO_PREPARE'
set -eu
echo '710e883cce7c00369fa7f066ca5e448d442b8f7ae08305e5965b9f84e2409cdf  cargo.lock' | sha256sum -c -
echo 'e29fb3d30efc1bb51a32c0207f89c77315cf661cdb693bd1d1676e96f941b125  cargo.patch' | sha256sum -c -
mkdir stable
tar --strip-components=1 --no-same-owner --no-same-permissions -xzf cargo.tgz -C stable
echo '2b9db4db7db3ea508a28203eb0507520d6e21314301464b77ae5efed36d88bcf  stable/Cargo.lock' | sha256sum -c -
# This is the git-commit-info format consumed by Cargo's own build script.
printf '%s\n' 3acc79c0c841844675bc53a605922dbfc441e750 3acc79c0c 2026-11-05 > stable/git-commit-info
patch --dry-run --fuzz=0 --forward --batch -p1 < cargo.patch
patch --fuzz=0 --forward --batch -p1 < cargo.patch
cp cargo.lock stable/Cargo.lock
CARGO_PREPARE
RUN cargo fetch --target "$(rustc --print host-tuple)" --manifest-path stable/Cargo.toml --locked
RUN --network=none <<'CARGO_COMPILE'
set -eu
export PATH="$PWD/auditbin:$PATH" CARGO_TARGET_DIR=/tmp/backport/build
export CFG_RELEASE_CHANNEL=stable CFG_RELEASE=1.100.1 CFG_VER_DESCRIPTION="Apollo Office worker"
export LIBSQLITE3_SYS_USE_PKG_CONFIG=1 CARGO_PROFILE_RELEASE_DEBUG=0
cd stable
cargo test --frozen -p cargo -p cargo-util --lib -j 2
cargo auditable build --frozen --release -p cargo --bin cargo -j 2
cmp Cargo.lock ../cargo.lock
install -m 755 "$CARGO_TARGET_DIR/release/cargo" ../cargo-built
readelf -SW ../cargo-built | grep -F '.dep-v0 '
readelf -d ../cargo-built > ../cargo.link
grep -F 'Shared library: [libsqlite3.so.0]' ../cargo.link
grep -F 'Shared library: [libcurl.so.4]' ../cargo.link
cd ..
rm -rf /tmp/backport/build
CARGO_COMPILE

# Only this merged toolchain is copied into the runtime. Never ship a
# lower layer containing the superseded Cargo or writable rustup proxies.
FROM sdk AS rustdist
RUN --network=none --mount=type=bind,from=cargobuild,source=/tmp/backport,target=/verified <<'CARGO_INSTALL'
set -eu
dest=$(rustup which cargo)
test "$dest" = "/usr/local/rustup/toolchains/1.100.1-$(rustc --print host-tuple)/bin/cargo"
test -f "$dest"
test ! -L "$dest"
install -m 755 /verified/cargo-built "$dest"
cmp "$dest" /verified/cargo-built
licenses=/usr/local/rustup/apollo-licenses
mkdir "$licenses"
cp /verified/stable/LICENSE-* "$licenses/"
set -- /verified/cargo/registry/src/*/faster-hex-2.2.0
test "$#" = 1
cp "$1/LICENSE" "$licenses/faster-hex"
cp -R "$1/LICENSE-THIRD-PARTY" "$licenses/faster-hex-dependencies"
chmod -R go-w /usr/local/rustup
CARGO_INSTALL

FROM worker AS tools
COPY --from=rustdist /usr/local/rustup/ /usr/local/rustup/
RUN --network=none <<'RUST_SDK'
set -eu
rustc --version
cargo fmt --version
cargo clippy --version
rustup target list --installed | grep -Fx wasm32-unknown-unknown
cargo -Vv > /tmp/cargo-version
grep -Fx 'cargo 1.100.1 (3acc79c0c 2026-11-05) (Apollo Office worker)' /tmp/cargo-version
grep -Fx 'commit-hash: 3acc79c0c841844675bc53a605922dbfc441e750' /tmp/cargo-version
grep -E '^libcurl: .* system ssl:OpenSSL/' /tmp/cargo-version
rm /tmp/cargo-version
RUST_SDK
RUN --mount=type=bind,from=nodebuild,source=/tmp/backport/node-v24.24.0/out/Release/node,target=/tmp/verified-node set -eux; \
    case "$(apk --print-arch)" in \
        x86_64|amd64) node_arch=x64; node_sha256=e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17 ;; \
        aarch64|arm64) node_arch=arm64; node_sha256=1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31 ;; \
        ppc64el) node_arch=ppc64le; node_sha256=1b9c39f20f4eaa1c54b2627effd91141c9c069e57dcc395d3bfe57e62d45ef72 ;; \
        s390x) node_arch=s390x; node_sha256=5051aa0174448b533fb43a470de638111931d9b4e3d136a238070fe3358a0046 ;; \
        *) echo "Unsupported Node.js worker architecture: $(apk --print-arch)" >&2; exit 1 ;; \
    esac; \
    curl --proto '=https' --proto-redir '=https' -fsSL "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-${node_arch}.tar.xz" -o /tmp/node.tar.xz; \
    printf '%s  %s\n' "$node_sha256" /tmp/node.tar.xz | sha256sum -c -; \
    tar -xJf /tmp/node.tar.xz --strip-components=1 -C /usr/local; \
    install -m 755 /tmp/verified-node /usr/local/bin/node; \
    cmp /tmp/verified-node /usr/local/bin/node; \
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
RUN --network=none <<'NODE_CHECK'
set -eu
readelf -lW /usr/local/bin/node | grep GNU_RELRO
readelf -dW /usr/local/bin/node | grep BIND_NOW
readelf -h /usr/local/bin/node | grep -E 'Type: +DYN'
node - <<'JS'
'use strict'
const assert = require('node:assert/strict')
const { DatabaseSync } = require('node:sqlite')
assert.equal(process.versions.node, '24.24.0')
assert.equal(process.versions.icu, '78.3')
assert.equal(process.versions.sqlite, '3.55.0')
const db = new DatabaseSync(':memory:')
assert.equal(db.prepare('select sqlite_source_id() id').get().id,
    '2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56alt1')
const options = new Set(db.prepare('pragma compile_options').all().map(row => row.compile_options))
for (const name of ['COLUMN_METADATA', 'DBSTAT_VTAB', 'FTS3', 'FTS3_PARENTHESIS',
    'FTS5', 'GEOPOLY', 'MATH_FUNCTIONS', 'PERCENTILE', 'PREUPDATE_HOOK', 'RBU',
    'RTREE', 'SESSION']) assert(options.has('ENABLE_' + name), name)
db.exec("create virtual table docs using fts5(title); insert into docs values ('amanhã')")
assert.equal(db.prepare('select count(*) n from docs where docs match ?').get('amanha').n, 1)
db.close()
assert.equal(new Intl.DateTimeFormat('pt-PT', {month:'long', timeZone:'UTC'}).format(0), 'janeiro')
assert.equal([...new Intl.Segmenter('pt-PT').segment('a\u0303')].length, 1)
JS
NODE_CHECK
# npm 12.2.3 still bundles vulnerable glob, minimatch and PostCSS parser.
# Verify the complete consumer set before porting the two major upgrades.
RUN --mount=type=tmpfs,target=/tmp/updates --mount=type=bind,from=rusttools,source=/tmp/backport,target=/tmp/cli <<'MODULES'
set -eu
cd /tmp/updates
fetch() {
    name=${1##*/}
    curl --proto '=https' --proto-redir '=https' --retry 3 -fsSL "https://registry.npmjs.org/$1/-/$name-$2.tgz" -o "$name.tgz"
    echo "$3  $name.tgz" | sha512sum -c -
}
fetch glob 14.0.9 6ffe969e9e3861a0d612382c51db8f78eab65ffd7f66f851a523b0288e7e4290ad2ca1a90b274c5ee4037268aa14e568b133a823e83bbd7c19ae6a73f5b53d2f
fetch minimatch 11.0.27 1d0692166a13e42cbbb35717124d977981c7cb069ce35af3b3b4ca6e80134205326979a012df95f8c10192751d3240d349a11d8d49b850f98e0ab59469f47dfd
fetch path-scurry 3.0.3 21eddcdc5fbb5893940abd2bf15f2e12e9d8e528f83c6143a0166f170ec998726cffe1f91992be1ac20cf2d1cc719cbb736ed98fe53534e715cea942eed049a6
fetch @isaacs/nonrecursive-glob-match 1.1.13 6a9d877456111953adbe5116728e14eabae8286f1e1488d50993e081b081cdcb4643f6ff53a005a5f62241acc4929a3b687c5fe9eeeb2638ee46db5b7200b295
fetch brace-expansion 5.1.6 e6510543e974c9cc329d191cedff429f2df63dedad981bc4d86eeab655d1f9b168dbbd23f4dd2fe69503b89403cdbcc53f05631048a3b3bd0531e027bf86ec4b
fetch postcss-selector-parser 7.1.8 e02ac3d5274a571ddb58e5c6e8c879608f6cfcd4c480cab84fe3b44f8c23d89a868716e2f0100f73c04960356b54ea9705b5865fb60c3b77f795d392b1c7427b
fetch pnpm 12.31.0 90cdfee8c65ef9820815252693b0ca14d16bb15283fb5729d82b37dc33c46f69a0dc2539c0cca8a7f737a5a1e20a351d630611ce0809504f824daa7e36f4b9d0
fetch yarn 1.22.22 a6b2f7906b721bba3d67d4aff083df04dad64c399707841b7acf00f6b133b7ac24255f2652fa22ae3534329dc6180534e98d17432037ff6fd140556e2bb3137e
case "$(apk --print-arch)" in
    x86_64) arch=x64; hash=15b5e3cc5c56c51c66360783e8cebf6081d0b80fb3dff872be53ea0afadf7bc68dd2f7a4bfe414a7b16bbad230a9dda2aa1392b995901c24ee95174257f433ea ;;
    aarch64) arch=arm64; hash=cec1d7bec4ea30373274e63a0c60f825e36a5890fbe0818f93e5287687d7080a814336b504a9dab66249828af2a8fe8cb299dce3e7087465d2972901e26c1b1e ;;
    *) echo 'No verified pnpm binary for this architecture' >&2; exit 1 ;;
esac
fetch "@pnpm/exe.linux-$arch" 12.31.0 "$hash"
dest=/usr/local/lib/node_modules/npm/node_modules
for pkg in glob minimatch path-scurry @isaacs/nonrecursive-glob-match brace-expansion postcss-selector-parser; do
    mkdir -p "$pkg"
    tar -xzf "${pkg##*/}.tgz" --strip-components=1 -C "$pkg"
done
cd "$dest/.."
node - <<'JS'
const fs = require('node:fs')
const path = require('node:path')
const assert = require('node:assert/strict')
const targets = {
  glob: ['13.0.6', '14.0.9'],
  minimatch: ['10.2.5', '11.0.27'],
  'path-scurry': ['2.0.2', '3.0.3'],
  'brace-expansion': ['5.0.12', '5.1.6'],
  '@isaacs/nonrecursive-glob-match': [null, '1.1.13'],
  'postcss-selector-parser': ['7.1.6', '7.1.8'],
}
const read = file => JSON.parse(fs.readFileSync(file, 'utf8'))
const expected = [
  'npm glob ^13.0.6', 'npm minimatch ^10.2.5',
  'cacache glob ^13.0.0', 'libnpmdiff minimatch ^10.0.3',
  'npm-packlist glob ^13.0.6', '@npmcli/arborist minimatch ^10.0.3',
  '@npmcli/map-workspaces glob ^13.0.0', '@npmcli/map-workspaces minimatch ^10.0.3',
  '@npmcli/package-json glob ^13.0.0', '@npmcli/query postcss-selector-parser ^7.0.0',
  '@tufjs/models minimatch ^10.2.1', 'ignore-walk minimatch ^10.0.3',
]
const actual = []
for (const [name, [old, version]] of Object.entries(targets)) {
  const pkg = read('/tmp/updates/' + name + '/package.json')
  assert.equal(pkg.name, name)
  assert.equal(pkg.version, version)
  const file = 'node_modules/' + name + '/package.json'
  assert.equal(fs.existsSync(file) ? read(file).version : null, old)
}
for (const file of ['package.json', ...fs.readdirSync('node_modules',{recursive:true})
  .filter(f => path.basename(f) === 'package.json').map(f => 'node_modules/' + f)]) {
  const pkg = read(file)
  if (Object.hasOwn(targets, pkg.name)) {
    assert.equal(file, 'node_modules/' + pkg.name + '/package.json')
    continue
  }
  let changed = false
  for (const [name, spec] of Object.entries(pkg.dependencies || {})) {
    if (!Object.hasOwn(targets, name)) continue
    actual.push([pkg.name, name, spec].join(' '))
    pkg.dependencies[name] = targets[name][1]
    changed = true
  }
  if (changed) fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + '\n')
}
assert.deepEqual(actual.sort(), expected.sort())
JS
for pkg in glob minimatch path-scurry @isaacs/nonrecursive-glob-match brace-expansion postcss-selector-parser; do
    if test -d "$dest/$pkg"; then mv "$dest/$pkg" "/tmp/updates/old-${pkg##*/}"; fi
    mv "/tmp/updates/$pkg" "$dest/$pkg"
done
npm install --global --offline --ignore-scripts --no-audit --no-fund --cache /tmp/updates/cache /tmp/updates/pnpm.tgz /tmp/updates/yarn.tgz
native="/usr/local/lib/node_modules/pnpm/node_modules/@pnpm/exe.linux-$arch"
test ! -e "$native"
mkdir -p "$native"
tar -xzf "/tmp/updates/exe.linux-$arch.tgz" --strip-components=1 -C "$native"
# Install the locally rebuilt commands. Keep the upstream npm wrapper and
# platform metadata, replacing the native payload in the extraction layer.
install -m 755 /tmp/cli/pnpm-built "$native/pnpm"
cmp /tmp/cli/pnpm-built "$native/pnpm"
test -x "$native/pnpm"
# The four package placeholders have no shebang until install.js runs.
# Keep lifecycle scripts disabled and make execve reach the one audited ELF.
wrapper=/usr/local/lib/node_modules/pnpm
for command in pnpm pn pnpx pnx; do
    test "$(readlink -f "/usr/local/bin/$command")" = "$wrapper/$command"
    test -f "$wrapper/$command"
    test ! -L "$wrapper/$command"
    ln -sfT "node_modules/@pnpm/exe.linux-$arch/pnpm" "$wrapper/$command"
    test "$(readlink -f "/usr/local/bin/$command")" = "$native/pnpm"
done
install -m 755 /tmp/cli/fnm-built /usr/local/bin/fnm
cmp /tmp/cli/fnm-built /usr/local/bin/fnm
test "$(fnm --version)" = 'fnm 1.39.0'
test "$(pnpm --version)" = 12.31.0
MODULES
RUN --network=none --mount=type=tmpfs,target=/tmp/pattern-check <<'PATTERNS'
set -eu
test "$(pnpm --version)" = 12.31.0
test "$(yarn --version)" = 1.22.22
su-exec nobody /usr/bin/python3 -I -S - <<'PY'
import subprocess
env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": "/nonexistent",
       "pnpm_config_pm_on_fail": "error", "pnpm_config_offline": "true"}
for tool, version in (("pnpm", "12.31.0"), ("npm", "12.2.3"), ("yarn", "1.22.22")):
    actual = subprocess.check_output(["/usr/local/bin/" + tool, "--version"], env=env, cwd="/", timeout=15)
    if actual != (version + "\n").encode("ascii"):
        raise SystemExit("wrong installed tool")
PY
(
    cd /tmp/pattern-check
    export HOME="$PWD" pnpm_config_pm_on_fail=error pnpm_config_offline=true
    mkdir manager
    cd manager
    printf '%s\n' '{"name":"example","version":"1.0.0","packageManager":"pnpm@12.30.1"}' > package.json
    if pnpm --version >out 2>&1; then exit 1; fi
    grep -F ERR_PNPM_BAD_PM_VERSION out
    printf '%s\n' '{"name":"example","version":"1.0.0","private":true}' >package.json
    pnpm install --offline --ignore-scripts
    test -s pnpm-lock.yaml
    pnpm install --offline --ignore-scripts --frozen-lockfile
)
cd /usr/local/lib/node_modules/npm
node - <<'JS'
const assert = require('node:assert/strict')
const semver = require('semver')
const fs = require('node:fs')
const read = name => JSON.parse(fs.readFileSync('node_modules/' + name + '/package.json','utf8'))
for (const name of ['glob','minimatch','path-scurry','brace-expansion','@isaacs/nonrecursive-glob-match','postcss-selector-parser']) {
  for (const [dep,range] of Object.entries(read(name).dependencies || {})) {
    assert(semver.satisfies(read(dep).version, range), name + ' -> ' + dep)
  }
}
const {minimatch, Minimatch} = require('minimatch')
assert(minimatch('lib/a.js','{lib,src}/**/*.js'))
assert(!new Minimatch('lib/*.js').match('src/a.js'))
assert.equal(require('glob').globSync('node_modules/{glob,minimatch}/package.json').length, 2)
assert.equal(require('postcss-selector-parser')().processSync('[name="alpha"]'), '[name="alpha"]')
JS
cd /tmp/pattern-check
export npm_config_cache=/tmp/pattern-check/cache npm_config_offline=true
mkdir -p packages/alpha packages/beta
printf '%s\n' '{"name":"test","private":true,"workspaces":["packages/*"]}' > package.json
for workspace in alpha beta; do
    printf '{"name":"%s","version":"1.0.0","files":["src/**/*.js"]}\n' "$workspace" > "packages/$workspace/package.json"
done
mkdir -p packages/alpha/src
touch packages/alpha/src/file.js packages/alpha/omit.txt
npm install --no-audit --ignore-scripts
npm query '.workspace' > query.json
node -e 'require("node:assert/strict").deepEqual(require("./query.json").map(p=>p.name).sort(), ["alpha","beta"])'
npm pack --workspace alpha --json > pack.json
tar -tzf alpha-1.0.0.tgz > members
LC_ALL=C sort members > actual
printf '%s\n' package/package.json package/src/file.js > expected
diff -u expected actual
PATTERNS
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
ENV FNM_DIR=/opt/apollo-fnm APOLLO_OFFICE_FNM=1
COPY --from=golang:1.27.5-trixie@sha256:9e90ede802d84ae4c908cea5ebd9751386bd5c925d94e51c45b38844341e4e50 /usr/local/go/ /usr/local/go/
RUN ln -s /usr/local/go/bin/go /usr/bin/go && ln -s /usr/local/go/bin/gofmt /usr/bin/gofmt \
    && test "$(go env GOVERSION)" = go1.27.5 && printf "package main\n" | gofmt >/dev/null
ENV CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0 PIP_BREAK_SYSTEM_PACKAGES=1
WORKDIR /work
FROM tools AS expatbuild
WORKDIR /tmp/expat
RUN <<'EXPAT_SOURCES'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://deb.debian.org/debian/pool/main/e/expat/expat_2.11.0.orig.tar.gz expat.orig.tar.gz 4b85df712560046e50a272887c0d558ad0c58528dd49fd40cae3630993d4e813
fetch https://github.com/libexpat/libexpat/commit/ae1ada35c87169f48202ac37b007c27c92cc5a61.patch 1537.patch 55350bc82eeb09b0626bda68f590ebdeafc271b064b947e7cbd40e4924df2351
fetch https://github.com/libexpat/libexpat/commit/d6febd894fd9e1df62af203d16bd478f7e7e50b4.patch 1535.patch 35b59e599d77edd4954183c6a30d913f832e87f9bcfb93ce4ea0be5316dd3666
fetch https://github.com/libexpat/libexpat/commit/3d0b684cc3b4870d3c28ad5f61bc0b67b1f2e181.patch 1538.patch fd1ae28d5fc415fce1f77c1f96c8b0ec9aab3fff8a75261b7f64f3a6c03b195f
fetch https://github.com/libexpat/libexpat/commit/506dc1424afcfea4837f3b402aa9de0ce44e08b4.patch 1542.patch 10a92e36195823d64fa8b85967706063a30b1dcf48b85399ebe81722cde01129
fetch https://github.com/libexpat/libexpat/commit/c878885fe8fbee8b63ab2d7068be70c83cd7f1b4.patch 1545.patch 8bb91dbb2648a0d5ea22794d69b299f459041c525dfe9da042d4c10a9cd0f8e4
fetch https://github.com/libexpat/libexpat/commit/d1ad6236463e56f3ea594cb74418c920db6e85c1.patch 1531.patch 40bc3441212f1ef842f44902a6c0a423cdb6e5cb615713bb5f33f21b7d91e210
fetch https://github.com/libexpat/libexpat/commit/e263ba0223b802e24d2541f6140f667cef505e86.patch 1534.patch a868da14ac92c5171adbe276eabb2677f871cabdc9ed2cdb420ab5dde4ba71c9
fetch https://github.com/libexpat/libexpat/commit/ed7fd9b9f5f6c1cf6186e6a6b2e52b648f4e5c19.patch 1543.patch 0a22cafb465031765b3108425fe58f9ec42521e312120c96d9ac2f4322e02c8d
fetch https://github.com/libexpat/libexpat/commit/33aca750d7b18cd35dab4f231ed3b1b78e0e4ae0.patch 1555.patch 25476d75d476adcb75c93f20db3399f2124df440251359f7f4e0b159b2bde48e
fetch https://github.com/libexpat/libexpat/commit/a623cd8f5e5eb50749f9ebf41b589c8f2f62b13b.patch 1554.patch f71f7fed2f7a6b18522ee48eab0eee981a6e95db855a34e5d7423827952661d8
fetch https://github.com/libexpat/libexpat/commit/c50efcc773af493b39721dd8c05c61b6e7810f60.patch 1558.patch 0bae3b3584dc19b9ebe4428ff9363abe41a8362309131954ea96268e0c677f82
fetch https://github.com/libexpat/libexpat/commit/91590ace724e796cb177e1c14051ff937bc1c2ae.patch 1582.patch 794aada9a4f7dc8ccb787c5ab958aec60b165055c558a013582bfadc6e3f722a
fetch https://github.com/libexpat/libexpat/commit/d2fde09e5503f8ff70750f92f37292be2748b15c.patch 1575.patch a33ca7a7f5c969dc4769559a1554e5b95e28adefbeb6b87eaa4d3593cd253ff9
chown 65534:65534 .
EXPAT_SOURCES
USER 65534:65534
RUN --network=none <<'EXPAT_BUILD'
set -eu
export HOME=/tmp
mkdir src
cd src
tar -xf ../expat.orig.tar.gz --strip-components=1
for id in 1537 1535 1538 1542 1545; do
    patch --fuzz=0 --batch --forward -p1 < "../$id.patch"
done
cd expat
echo "9970d7ce7ad0f89d9167bafab1323cf933fb739b2ad936ce126268a98a6d11f5  lib/xmlparse.c" | sha256sum -c -
cd ..
# 1534 also edits upstream CI. Only its library change belongs in the worker.
git apply --include=expat/lib/xmlparse.c ../1534.patch
# Keep the prerequisite parser lifetime fixes and tests for 1575.
for id in 1531 1543 1555 1554 1558 1582 1575; do
    patch --fuzz=0 --batch --forward -p1 < "../$id.patch"
done
cd expat
echo "ab3cb4ca55f3f1ad487e2b1201a21d6f31228467902c24ece9fa7fa860b8d643  lib/xmlparse.c" | sha256sum -c -
echo "41185ef1d20a472aebf2dd221453e1d5b9781aea3a980f331ee2def41cb95bb7  lib/expat.h" | sha256sum -c -
for abi in char ushort; do
    set --
    if test "$abi" = ushort; then
        # Upstream C tools require char or wchar_t. Test this ABI against the installed library.
        set -- -DEXPAT_BUILD_EXAMPLES=OFF -DEXPAT_BUILD_TESTS=OFF -DEXPAT_BUILD_TOOLS=OFF
    fi
    cmake -S . "$@" -B "build-$abi" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
        -DCMAKE_INSTALL_LIBDIR=lib -DEXPAT_CHAR_TYPE="$abi" -DCMAKE_C_FLAGS='-D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection' \
        -DCMAKE_SHARED_LINKER_FLAGS='-Wl,-z,now,-z,relro'
    cmake --build "build-$abi" -j 4
    if test "$abi" = char; then
        ctest --test-dir build-char --output-on-failure --no-tests=error
        build-char/tests/runtests --verbose > /tmp/expat/results
        grep -E '^100%: Checks: [1-9][0-9]+, Failed: 0$' /tmp/expat/results
    fi
    DESTDIR="/tmp/expat/$abi" cmake --install "build-$abi"
done
# One error code appended to the public enum. Check the original declarations.
sed '/Added in 2.12.0/,+3d' /tmp/expat/char/usr/include/expat.h > original.h
cmp /usr/include/expat.h original.h
for file in expat_config.h expat_external.h; do
    cmp "/usr/include/$file" "/tmp/expat/char/usr/include/$file"
done
EXPAT_BUILD
FROM backports AS icubuild
RUN <<'ICU_SOURCE'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://codeload.github.com/unicode-org/icu/tar.gz/ddc6b66926bfac6036144ca9902992a0d6d50af9 icu.tar.gz a97ebb39a6092356c5dbb3b9a72db8acf4602e4ce9597a2815f5a2488394ff2a
fetch https://github.com/unicode-org/icu/commit/589ae9b8ee24409c0658d46c892830c5c2c89c52.patch icu.patch f153e471e602d51a67d622d7c3622be4de8ee9c7d00da66327f818268e82f56a
ICU_SOURCE
RUN --network=none <<'ICU_BUILD'
set -eu
export HOME=/tmp
export CFLAGS='-O2 -D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection -fPIC'
export CXXFLAGS="$CFLAGS -fno-semantic-interposition"
export LDFLAGS='-Wl,-z,now,-z,relro'
tar -xzf icu.tar.gz --strip-components=1
patch --fuzz=0 --forward --batch -p1 < icu.patch
cd icu4c/source
# Preserve the package's current tzdata and everything outside the common library.
./configure --prefix=/usr --sysconfdir=/etc --with-data-packaging=archive --disable-samples --enable-static --mandir=/usr/share/man --sbindir=/usr/bin
mkdir -p lib
make -C stubdata -j 3
make -C common -j 3
test -s lib/libicuuc.a
test -s lib/libicuuc.so.79.1
ICU_BUILD
FROM backports AS xbuild
RUN <<'X_SOURCE'
set -eu
file=xorg-server-26.1.0.tar.xz
bytes=2890148
digest=c6733ccc95bef576112c8df23ad76284352e339fefbdf60758376522db835f1c
for base in https://xorg.freedesktop.org/archive/individual/xserver https://distfiles.alpinelinux.org/distfiles/edge; do
    rm -f server.part
    if http=$(curl -q --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 60 \
        --max-filesize "$bytes" --fail --silent --show-error --write-out '%{http_code}' \
        "$base/$file" -o server.part); then
        test "$http" = 200 && test "$(wc -c < server.part)" = "$bytes" && \
            echo "$digest  server.part" | sha256sum -c - || { echo APOLLO_XSERVER_INTEGRITY_FAILED >&2; exit 1; }
        mv server.part server.tar.xz
        exit 0
    else
        rc=$?
        case "$rc:$http" in
            6:*|7:*|18:*|28:*|52:*|56:*|22:404|22:408|22:429|22:5??) echo "APOLLO_XSERVER_UNAVAILABLE $base $rc $http" >&2 ;;
            *) echo "APOLLO_XSERVER_DOWNLOAD_FAILED $rc $http" >&2; exit 1 ;;
        esac
    fi
done
echo APOLLO_XSERVER_SOURCES_EXHAUSTED >&2
exit 1
X_SOURCE
RUN --network=none <<'X_BUILD'
set -eu
export HOME=/tmp
export CFLAGS='-O2 -D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection -fPIC'
export CXXFLAGS="$CFLAGS -fno-semantic-interposition"
export LDFLAGS='-Wl,-z,now,-z,relro'
tar -xJf server.tar.xz --strip-components=1
# CVE-2023-5574: do not support Zaphod in the virtual test server. Keep
# multiple CRTCs on screen zero. Enforce this in Xvfb itself, before allocation.
python3 - <<'PY'
from pathlib import Path
src = Path("hw/vfb/InitOutput.c")
before = src.read_text()
start = before.index("        screenNum = atoi(argv[i + 1]);")
end = before.index("        if (vfbNumScreens <= screenNum)", start)
if before.count("screenNum = atoi(") != 1 or "(screenNum >= 255)" not in before[start:end]:
    raise RuntimeError("unrecognized Xvfb screen parser")
src.write_text(before[:start] + """        if (strcmp(argv[i + 1], "0") != 0)
            FatalError("Apollo Xvfb supports only protocol screen zero.\\n");
        screenNum = 0;

""" + before[end:])
PY
meson setup build --buildtype=plain --prefix=/usr --wrap-mode=nodownload \
    -Ddefault_font_path=/usr/share/fonts/misc -Dxkb_dir=/usr/share/X11/xkb -Dxkb_output_dir=/var/lib/xkb \
    -Dxorg=false -Dxnest=false -Dxephyr=false -Dglamor=true -Dxvfb=true -Dxcsecurity=true \
    -Dsuid_wrapper=false -Dsystemd_notify=true -Ddri2=true -Ddri3=true
meson compile -C build -j 3 Xvfb
test -x build/hw/vfb/Xvfb
X_BUILD
FROM backports AS gccbuild
RUN <<'HEADER'
set -eu
fetch() {
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 "$1" -o "$2"
    echo "$3  $2" | sha256sum -c -
}
fetch https://github.com/gcc-mirror/gcc/commit/4fcaf5b1154d9cb929c5e47b509f59a801e94a5c.patch erase.patch 266a046bd31674e1605b0f80ce3b51dad000e1f354be24c660afdd18d5cea352
HEADER
RUN --network=none <<'GCC_TEST'
set -eu
hdr=ext/pb_ds/detail/binary_heap_/erase_fn_imps.hpp
mkdir -p "libstdc++-v3/include/$(dirname "$hdr")"
cp "/usr/include/c++/16/$hdr" "libstdc++-v3/include/$hdr"
git apply erase.patch
echo "52a802ad368e284630bd7612898e9750862fcc2f4ee0e042657820f8b1826e50  libstdc++-v3/include/$hdr" | sha256sum -c -
g++ -Ilibstdc++-v3/include -O2 -Werror -Wall libstdc++-v3/testsuite/ext/pb_ds/regression/priority_queues_erase_if.cc -o test
./test
GCC_TEST
FROM tools AS payload
RUN --network=none --mount=type=bind,from=expatbuild,source=/tmp/expat,target=/inputs/expat \
    --mount=type=bind,from=icubuild,source=/tmp/backport/icu4c/source/lib,target=/inputs/icu \
    --mount=type=bind,from=xbuild,source=/tmp/backport/build/hw/vfb,target=/inputs/vfb \
    --mount=type=bind,from=sqlbuild,source=/tmp/backport/out,target=/inputs/sql \
    --mount=type=bind,from=gccbuild,source=/tmp/backport/libstdc++-v3/include,target=/inputs/gcc <<'PAYLOAD'
set -eu
mkdir /packages
cd /packages
# Keep the signed base package inventory, dependencies, licenses and PURLs.
# Track each local change in the replacement APK and its SPDX document.
python3 - <<'PY'
from datetime import datetime, timezone
from pathlib import Path
from shlex import quote
import hashlib
import json
import shutil
import uuid

groups = {
    "expat": ("2.11.0-r0", ("expat-dev", "libexpat1"), "Expat lifetime and DTD fixes through PR 1575"),
    "sqlite": ("3.55.0-r0", ("sqlite", "sqlite-dev", "sqlite-libs"), "SQLite FTS5 CVE-2026-152923,154739-154742"),
    "icu": ("79.1-r3", ("libicu79", "icu-dev"), "ICU-23572 safeClone"),
    "gcc": ("16.2.0-r5", ("libstdc++-dev",), "libstdc++ PR127656"),
    "xorg-server": ("26.1.0-r0", ("Xvfb",), "Xvfb single protocol screen CVE-2023-5574"),
}
header = "ext/pb_ds/detail/binary_heap_/erase_fn_imps.hpp"
substitutes = {
    "usr/include/c++/16/" + header: "gcc/" + header,
    "usr/bin/Xvfb": "vfb/Xvfb",
    "usr/lib/libicuuc.a": "icu/libicuuc.a",
    "usr/lib/libicuuc.so.79.1": "icu/libicuuc.so.79.1",
    "usr/lib/libexpat.so.1.14.0": "expat/char/usr/lib/libexpat.so.1.14.0",
    "usr/include/expat.h": "expat/char/usr/include/expat.h",
}
for fn in ("usr/bin/sqlite3", "usr/library/sqlite3.55.0/libtcl9sqlite3.55.0.so",
           "usr/lib/libsqlite3.so.3.55.0", "usr/lib/libsqlite3.a", "usr/include/sqlite3.h"):
    substitutes[fn] = "sql/" + fn

records = {}
for entry in Path("/lib/apk/db/installed").read_text().strip().split("\n\n"):
    lines = entry.splitlines()
    fields = {line[0]: line[2:] for line in lines if line[:2] in ("P:", "o:", "L:", "V:", "D:", "p:")}
    records[fields["P"]] = (fields, lines)

def stage(name, origin, version, desc):
    meta, lines = records[name]
    if (meta["o"], meta["V"]) != (origin, version):
        raise SystemExit("unreviewed package revision: " + name)
    root = Path(name)
    sbom = root / ("var/lib/db/sbom/" + name + "-" + version + ".spdx.json")
    for line in lines:
        if line.startswith("F:"):
            parent = line[2:]
        if not line.startswith("R:"):
            continue
        rel = parent + "/" + line[2:]
        if not rel.startswith(("usr/", "var/lib/db/sbom/")) or ".." in rel.split("/"):
            raise SystemExit("unsafe package path")
        dest = root / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        changed = substitutes.pop(rel, None)
        src = Path("/inputs") / changed if changed else Path("/") / rel
        shutil.copy2(src, dest, follow_symlinks=False)
    if name == "libexpat1":
        for src in Path("/inputs/expat/ushort/usr/lib").glob("libexpatw.so*"):
            shutil.copy2(src, root / "usr/lib" / src.name, follow_symlinks=False)
    doc = json.loads(sbom.read_bytes())
    packages = [p for p in doc["packages"] if p["name"] == name and p["SPDXID"].startswith("SPDXRef-Package-apk-")]
    doc["documentNamespace"] = "urn:uuid:" + str(uuid.uuid4())
    doc["creationInfo"]["created"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    doc["creationInfo"]["creators"].append("Tool: Apollo-Office-worker")
    if not packages or any(item["versionInfo"] != version for item in packages):
        raise SystemExit("unrecognized package SBOM")
    for item in packages:
        item.update(supplier="Organization: Apollo Office", description=desc)
    sbom.write_text(json.dumps(doc) + "\n")
    return meta

for origin, (version, names, desc) in groups.items():
    ver, rel = version.split("-r")
    pkg = {name: stage(name, origin, version, desc) for name in names}
    meta = pkg[names[0]]
    out = Path("recipes") / origin
    out.mkdir(parents=True)
    split = " ".join(f"{n}:part{i}:$CARCH" for i, n in enumerate(names) if n != origin)
    script = f"""# Maintainer: Apollo Office <build@example.invalid>
pkgname={origin}
pkgver={ver}
pkgrel={rel}
pkgdesc={quote("Apollo backport: " + desc)}
url=https://github.com/croquete1/ApolloOffice
arch={"all" if origin in names else "noarch"}
license={quote(meta["L"])}
options="!tracedeps !strip"
subpackages="{split}"
check() {{
    cd /payload
    sha256sum -c hashes-{origin}
}}
"""
    if origin not in names:
        script += 'package() { mkdir -p "$pkgdir"; }\n'
    checks = []
    for i, name in enumerate(names):
        fn, dest = ("package", "$pkgdir") if name == origin else (f"part{i}", "$subpkgdir")
        for path in sorted(Path(name).rglob("*")):
            if path.is_file() and not path.is_symlink():
                checks.append(hashlib.sha256(path.read_bytes()).hexdigest() + "  " + str(path))
        fields = pkg[name]
        if name == "libexpat1":
            fields["p"] += " so:libexpatw.so.1=1"
        script += f"""{fn}() {{
    depends={quote(fields["D"])}
    provides={quote(fields["p"])}
    mkdir -p "{dest}"
    cp -R /payload/{name}/. "{dest}/"
}}
"""
    Path("hashes-" + origin).write_text("\n".join(checks) + "\n")
    (out / "APKBUILD").write_text(script)
if substitutes:
    raise SystemExit("incomplete package updates")
PY
PAYLOAD
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f AS packages
RUN apk upgrade --no-cache && apk add --no-cache alpine-sdk && adduser -D builder && addgroup builder abuild && chown builder /etc/apk/keys
USER builder
WORKDIR /home/builder
RUN --network=none --mount=type=bind,from=payload,source=/packages,target=/payload --mount=type=tmpfs,target=/home/builder/.abuild <<'PACK'
set -eu
mkdir output
cp -R /payload/recipes apollo
export PACKAGER="Apollo Office <build@example.invalid>"
abuild-keygen -an
cp "$HOME"/.abuild/*.pub /etc/apk/keys/
# Alpine adds an explicit pkgconfig dependency for .pc files. Wolfi
# ships that command in pkgconf. Keep both package names resolvable.
mkdir apollo/apollo-pkgconfig-compat
cat > apollo/apollo-pkgconfig-compat/APKBUILD <<'PKG'
# Maintainer: Apollo Office <build@example.invalid>
pkgname=apollo-pkgconfig-compat
pkgver=1
pkgrel=0
pkgdesc="Provide abuild's pkgconfig dependency through Wolfi pkgconf"
url=https://github.com/croquete1/ApolloOffice
arch=noarch
license=MIT
provides="pkgconfig=3.0.11-r1"
check() { pkg-config --validate /payload/sqlite-dev/usr/lib/pkgconfig/sqlite3.pc; }
package() {
    depends="pkgconf=3.0.11-r1"
    mkdir -p "$pkgdir"
}
PKG
for origin in apollo-pkgconfig-compat expat icu gcc sqlite xorg-server; do
    (cd "apollo/$origin" && abuild)
done
for name in apollo-pkgconfig-compat expat-dev libexpat1 sqlite sqlite-libs sqlite-dev libicu79 icu-dev libstdc++-dev Xvfb; do
    cp "$HOME"/packages/apollo/*/"$name"-[0-9]*.apk output/
done
cp "$HOME"/.abuild/*.pub output/
PACK
FROM sqlbuild AS sqltests
# The rank/vocabulary regressions need this test-only static extension.
RUN curl --proto '=https' -fsS --retry 3 https://raw.githubusercontent.com/sqlite/sqlite/7e4e637d658a814dd8d5f3d0aa7a52d422428d45/ext/misc/vtablog.c -o vtablog.c \
    && echo "7cb49ad4ad334d0c42be35efa69b6c12f950924cd660110270608b48972e746f  vtablog.c" | sha256sum -c -
RUN --network=none <<'SQL_TESTS'
set -eu
export HOME=/tmp TCL_LIBRARY=/usr/library
cd sqlite-src-3550000
make clean
cp ../vtablog.c ext/misc/vtablog.c
sed -i '/sqlite3_series_init/{p;s/series/vtablog/g;}' src/test1.c
sed -i '\|ext/misc/series.c|{p;s|ext/misc/series.c|ext/misc/vtablog.c|;}' main.mk
test "$(grep -c sqlite3_vtablog_init src/test1.c)" = 2
./configure --enable-session
make -j 3 testfixture USE_AMALGAMATION=1 OPTS="-DSQLITE_ENABLE_DBSTAT_VTAB -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_SESSION -DSQLITE_ENABLE_PREUPDATE_HOOK"
SQL_TESTS
RUN --network=none <<'SQL_REGRESSIONS'
set -eu
export HOME=/tmp TCL_LIBRARY=/usr/library
cd sqlite-src-3550000
check_suite() {
    suite=$1; shift
    ./testfixture "$suite" > ../results || { cat ../results; exit 1; }
    grep -E '^0 errors out of [1-9][0-9]* tests' ../results
    for case_id in "$@"; do grep -Fx "$case_id... Ok" ../results; done
}
check_suite ext/fts5/test/fts5prefix2.test fts5prefix2-4-full-2 fts5prefix2-4-col-2 fts5prefix2-4-none-2
check_suite ext/fts5/test/fts5corruptB.test fts5corruptB-4.1
check_suite ext/session/sessioncorrupt.test sessioncorrupt-1.2
check_suite ext/fts5/test/fts5corruptD.test fts5corruptD-1.2
check_suite ext/fts5/test/fts5secure.test fts5secure-12.2
check_suite ext/fts5/test/fts5misc.test fts5misc-34.9.2
check_suite ext/fts5/test/fts5content.test fts5content-15.2
check_suite ext/fts5/test/fts5aux.test fts5aux-19.2
check_suite ext/fts5/test/fts5corrupt3.test
check_suite ext/fts5/test/fts5corrupt5.test
check_suite ext/fts5/test/fts5aux2.test
check_suite ext/fts5/test/fts5corruptC.test
check_suite ext/fts5/test/fts5rank.test
check_suite ext/fts5/test/fts5vocab.test
check_suite ext/fts5/test/fts5vocab2.test
check_suite ext/rtree/rtreeE.test
cc -O2 -I../out/usr/include test/c/unix-closerace1.c ../out/usr/lib/libsqlite3.a -lm -ldl -pthread -o closerace
timeout 45 ./closerace
printf '%s\n' verified > ../verified
SQL_REGRESSIONS
FROM tools AS patched
RUN --network=none --mount=type=bind,from=packages,source=/home/builder/output,target=/tmp/keys --mount=type=tmpfs,target=/tmp/expat-check <<'INSTALL'
set -eu
cd /tmp/expat-check
apk_record() {
    apk --repositories-file /dev/null --no-network --no-cache info -RP "$1" | LC_ALL=C sort
}
elf_record() {
    readelf -d "$1" > dynamic
    awk '/NEEDED|SONAME/{print $NF}' dynamic | LC_ALL=C sort
}
exports() {
    nm -D --defined-only "$1" > symbols
    awk '{print $2,$3}' symbols | LC_ALL=C sort
}
names='libexpat1 expat-dev libstdc++-dev Xvfb libicu79 icu-dev sqlite sqlite-dev sqlite-libs'
binaries='/usr/bin/Xvfb /usr/bin/sqlite3 /usr/lib/libicuuc.so.79 /usr/lib/libsqlite3.so.0 /usr/lib/libexpat.so.1 /usr/library/sqlite3.55.0/libtcl9sqlite3.55.0.so'
before() {
    for name in $names; do apk_record "$name" > "$name.metadata"; done
    for bin in $binaries; do elf_record "$bin" > "$(basename "$bin").dynamic"; done
    for lib in libicuuc.so.79 libsqlite3.so.0 libexpat.so.1; do
        exports "/usr/lib/$lib" > "$lib.symbols"
        test -s "$lib.symbols"
    done
    sqlite3 :memory: "pragma compile_options" > cli
    python3 -c 'import sqlite3;print(sqlite3.connect(":memory:").execute("pragma compile_options").fetchall())' > py
}
before
for dev in expat-dev icu-dev sqlite-dev; do
    echo pkgconfig >> "$dev.metadata"
    LC_ALL=C sort -o "$dev.metadata" "$dev.metadata"
done
echo so:libexpatw.so.1=1 >> libexpat1.metadata
LC_ALL=C sort -o libexpat1.metadata libexpat1.metadata
test "$(pkg-config --version)" = 3.0.11
apk add --keys-dir /tmp/keys --no-cache --no-network --repositories-file /dev/null /tmp/keys/*.apk
for name in $names; do
    apk --repositories-file /dev/null --no-network --no-cache info -d "$name" | grep -F 'Apollo backport: '
    apk_record "$name" > after
    diff -u "$name.metadata" after
done
for bin in $binaries; do
    elf_record "$bin" > after
    diff -u "$(basename "$bin").dynamic" after
done
for lib in libicuuc.so.79 libsqlite3.so.0; do
    exports "/usr/lib/$lib" > after
    diff -u "$lib.symbols" after
done
cp libexpat.so.1.symbols expected
for name in expat expatw; do
    exports "/usr/lib/lib$name.so.1" > actual
    diff -u expected actual
done
sqlite3 :memory: "pragma compile_options" > cli.after
diff -u cli cli.after
python3 -c 'import sqlite3;print(sqlite3.connect(":memory:").execute("pragma compile_options").fetchall())' > py.after
diff -u py py.after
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
INSTALL
FROM patched AS audit
RUN apk add --no-cache tcl-dev
WORKDIR /tmp/xml-build
RUN set -eu; \
    curl --proto '=https' --proto-redir '=https' --retry 3 -fsSL https://api.launchpad.net/1.0/bugs/2141260/+attachment/5944402/data -o cve-2026-6653.xml; \
    echo "748d3eb30c5ea70f33ca161cbc5787e3de08968bfd7317bedd607887c35e9d13  cve-2026-6653.xml" | sha256sum -c -; \
    chown 65534:65534 .
USER 65534:65534
RUN --network=none <<'XMLCVE'
set -eu
check_dir=/tmp/xml-build/cve-check
mkdir -p "$check_dir"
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
cc -Wall -Werror -I/usr/include/libxml2 "$check_dir/repro.c" -lxml2 -o "$check_dir/repro"
readelf -d "$check_dir/repro" | grep -F '[libxml2.so.16]'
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
XMLCVE
RUN --network=none --mount=type=bind,from=sqlbuild,source=/tmp/backport/sqlite-src-3550000/manifest.uuid,target=/tmp/uuid <<'SQLCVE'
set -eu
export TCL_LIBRARY=/usr/library
python3 - <<'PY'
import sqlite3
from pathlib import Path
if sqlite3.sqlite_version != "3.55.0":
    raise RuntimeError("Unexpected SQLite version")
src = sqlite3.connect(":memory:").execute("select sqlite_source_id()").fetchone()[0]
if src.split()[2][:60] != Path("/tmp/uuid").read_text().strip()[:60]:
    raise RuntimeError("SQLite source mismatch")
PY
tclsh <<'TCL' > tcl-report
package require sqlite3
sqlite3 db :memory:
db eval {CREATE VIRTUAL TABLE t USING fts5(body); INSERT INTO t VALUES('alpha');}
puts [db onecolumn {SELECT count(*) FROM t('alpha')}]
db close
TCL
grep -Fx 1 tcl-report
printf '%s\n' verified > /tmp/xml-build/result
SQLCVE
FROM patched AS verified
RUN --network=none --mount=type=bind,from=sqltests,source=/tmp/backport/verified,target=/tmp/sql set -eu; grep -Fx verified /tmp/sql
RUN --network=none --mount=type=bind,from=audit,source=/tmp/xml-build/result,target=/tmp/verified set -eu; grep -Fx verified /tmp/verified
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
su-exec nobody cc -Wall -Werror probe.c -o probe -lXi -lXrender -lXtst -lX11
su-exec nobody python3 - <<'PY'
import os
import subprocess

denied = subprocess.run(["Xvfb", "-nolisten", "tcp", "-screen", "1", "640x480x24"],
                        capture_output=True, timeout=10)
if denied.returncode == 0 or b"only protocol screen zero" not in denied.stderr:
    raise RuntimeError("Xvfb accepted an extra protocol screen")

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

# Require the pinned Wolfi revisions and our signed backports exercised by the ABI and regression checks.
# Reconcile new package revisions with the upstream advisories before promotion.
RUN --network=none <<'RUNTIME'
set -eu
for package in linux-headers=7.4-r0 libxml2-16=2.15.4-r6 sqlite-libs=3.55.0-r0 \
    python-3.13-base=3.13.18_git20261215-r0 util-linux=2.42.4-r4 libx11-6=1.8.14-r5 \
    libxext6=1.3.7-r6 libxi6=1.8.4-r2 libxrender1=0.9.13-r2 libxtst6=1.2.6-r2 \
    libxfixes=6.0.2-r5 xorg-server=26.1.0-r0; do
    test "$(apk --no-network --no-cache info -v --installed "${package%=*}")" = "${package%=*}-${package#*=}"
done
for tool in git cargo rustc node npm python3 gcc g++ make cmake clang bzip2 go; do
    command -v "$tool" >/dev/null
done
test ! -e /usr/bin/ssh && test ! -e /usr/bin/wget
for tool in ssh wget mount umount dpkg-source dpkg-buildpackage abuild; do
    if command -v "$tool"; then exit 1; fi
done
test -f /usr/libexec/Xorg.wrap
chmod u-s,g-s /usr/libexec/Xorg.wrap
find / -xdev -type f \( -perm -4000 -o -perm -2000 \) > /tmp/privileged
test ! -s /tmp/privileged
rm /tmp/privileged
find /usr/local/cargo /usr/local/rustup -xdev \( -type f -o -type d \) \( ! -uid 0 -o -perm /022 \) > /tmp/writable-sdk
test ! -s /tmp/writable-sdk
rm /tmp/writable-sdk
busybox --list > /tmp/applets
if grep -Ex 'mount|umount|wget|ssh' /tmp/applets; then exit 1; fi
rm /tmp/applets
python3 -m pytest --version
RUNTIME
RUN --network=none --mount=type=bind,from=gccbuild,source=/tmp/backport/libstdc++-v3/testsuite/ext/pb_ds/regression/priority_queues_erase_if.cc,target=/tmp/erase.cc --mount=type=tmpfs,target=/tmp/native <<'NATIVE'
set -eu
cd /tmp/native
# Exercise the installed header, not just the build tree.
g++ -O2 -Wall -Werror /tmp/erase.cc -o erase
./erase
cat > clone.c <<'C'
#include <unicode/ucnv.h>
int main(void) {
    UErrorCode status = U_ZERO_ERROR;
    UConverter *original = ucnv_open("x11-compound-text", &status);
    if (!original || U_FAILURE(status)) return 1;
    UConverter *copy = ucnv_clone(original, &status);
    if (!copy || U_FAILURE(status)) return 2;
    ucnv_close(original);
    ucnv_reset(copy);
    ucnv_close(copy);
    return 0;
}
C
cc -O2 -Wall -Werror clone.c -licuuc -o dynamic
cc -O2 -Wall -Werror clone.c /usr/lib/libicuuc.a -licudata -lstdc++ -lm -o archive
./dynamic
./archive
cat > sqlite.c <<'C'
#include <sqlite3.h>
#include <string.h>
int main(void) {
    if (!sqlite3_threadsafe() || strcmp(sqlite3_sourceid(), SQLITE_SOURCE_ID)) return 1;
    sqlite3 *db = 0;
    if (sqlite3_open(":memory:", &db) != SQLITE_OK) return 2;
    int rc = sqlite3_exec(db, "CREATE VIRTUAL TABLE t USING fts5(body);"
                              "INSERT INTO t VALUES('success');"
                              "INSERT INTO t(t) VALUES('integrity-check');", 0, 0, 0);
    return sqlite3_close(db) != SQLITE_OK || rc != SQLITE_OK;
}
C
cc -Wall -Werror sqlite.c /usr/lib/libsqlite3.a -lm -pthread -ldl -o local
./local
cc -Wall -Werror sqlite.c -lsqlite3 -o shared
./shared
sqlite3 :memory: "CREATE VIRTUAL TABLE t USING fts5(body); INSERT INTO t VALUES('alpha'); SELECT count(*) FROM t('alpha');" > count
grep -Fx 1 count
NATIVE

# Ship only the verified files. Replaced libraries in the build layers must
# not be retrievable from the distributed image or its saved archive.
# The runtime provides /dev. Never ship device nodes from the build root.
FROM scratch
COPY --from=verified --exclude=dev/console --exclude=dev/null --exclude=dev/random \
    --exclude=dev/urandom --exclude=dev/zero / /
ENV PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup \
    FNM_DIR=/opt/apollo-fnm APOLLO_OFFICE_FNM=1 \
    CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0 PIP_BREAK_SYSTEM_PACKAGES=1
WORKDIR /work
USER 65532:65532
CMD ["/bin/sh", "-l"]
LABEL io.apollo-office.worker-tools="2026.12.27.2" \
      org.opencontainers.image.title="Apollo Office worker" \
      org.opencontainers.image.source="https://github.com/croquete1/ApolloOffice"
