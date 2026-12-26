#!/bin/sh
# Builds step2stl.cpp and collects the Open CASCADE libraries it needs, for the target architecture:
#   build-step.sh <deb arch> <gnu triple> <compiler> <out dir>
# The libraries come from Ubuntu's own packages, unpacked rather than installed, so this also works
# for an architecture that isn't the build machine's (nothing of the target's is ever run).
set -eu
arch=$1; triple=$2; cxx=$3; out=$4
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
mkdir -p "$out/bin" "$out/lib"

# The target's package index, beside the build machine's own. arm64 lives on another mirror.
codename=$(. /etc/os-release && echo "$VERSION_CODENAME")
case "$arch" in
    amd64) mirror=${UBUNTU_AMD64:-http://archive.ubuntu.com/ubuntu} ;;
    arm64) mirror=${UBUNTU_ARM64:-http://ports.ubuntu.com/ubuntu-ports} ;;
    *) echo "unsupported architecture: $arch" >&2; exit 1 ;;
esac
mkdir -p "$work/lists/partial" "$work/cache/partial" "$work/debs"
cat > "$work/target.sources" <<END
Types: deb
URIs: $mirror
Suites: $codename $codename-updates $codename-security
Components: main universe
Architectures: $arch
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
END
apt() {
    apt-get -o APT::Architecture="$arch" -o APT::Architectures="$arch" \
        -o APT::Sandbox::User=root \
        -o Dir::Etc::SourceList=/dev/null -o Dir::Etc::SourceParts="$work/sources.d" \
        -o Dir::State::Lists="$work/lists" -o Dir::Cache="$work/cache" "$@"
}
mkdir "$work/sources.d"
mv "$work/target.sources" "$work/sources.d/"
apt update
(
    cd "$work/debs"
    apt download \
        libocct-foundation-dev libocct-modeling-data-dev libocct-modeling-algorithms-dev libocct-data-exchange-dev \
        libocct-visualization-dev \
        libocct-foundation-7.6t64 libocct-modeling-data-7.6t64 libocct-modeling-algorithms-7.6t64 \
        libocct-data-exchange-7.6t64 libtbb12 libtbbmalloc2
)
for deb in "$work"/debs/*.deb; do
    dpkg-deb -x "$deb" "$work/root"
done
libs=$work/root/usr/lib/$triple

# DT_RPATH, not RUNPATH: it goes before LD_LIBRARY_PATH (which names Orca's own libraries) and also
# holds for what the libraries themselves need.
"$cxx" -O2 -std=c++17 -isystem "$work/root/usr/include/opencascade" "$here/step2stl.cpp" \
    -o "$out/bin/step2stl" -s -L"$libs" -Wl,-rpath-link,"$libs" -Wl,--disable-new-dtags \
    -Wl,-rpath,'$ORIGIN/../lib' -lTKSTEP -lTKXSBase -lTKMesh -lTKTopAlgo -lTKBRep -lTKMath -lTKernel

# Everything it needs, and what that needs. The rest (libstdc++, libc) is in the runtime image.
needed() { "${triple}-objdump" -p "$1" | awk '$1 == "NEEDED" { print $2 }'; }
todo=$(needed "$out/bin/step2stl")
while [ -n "$todo" ]; do
    next=
    for lib in $todo; do
        [ -e "$libs/$lib" ] && [ ! -e "$out/lib/$lib" ] || continue
        cp -L "$libs/$lib" "$out/lib/$lib"
        next="$next $(needed "$out/lib/$lib")"
    done
    todo=$(echo $next)
done
for lib in $("${triple}-objdump" -p "$out"/bin/* "$out"/lib/* | awk '$1 == "NEEDED" { print $2 }' | sort -u); do
    case "$lib" in
        libstdc++.so.6 | libgcc_s.so.1 | libm.so.6 | libc.so.6 | ld-linux-*) ;;
        *) [ -e "$out/lib/$lib" ] || { echo "missing library: $lib" >&2; exit 1; } ;;
    esac
done
# Open CASCADE is LGPL-2.1 with an exception, TBB is Apache-2.0: their notices go along.
for p in libocct-foundation-7.6t64 libtbb12; do
    cp "$work/root/usr/share/doc/$p/copyright" "$out/$p.copyright"
done
du -sh "$out"
