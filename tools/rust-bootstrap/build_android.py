#!/usr/bin/env python3
"""Cross-compile libca_bootstrap.so (Android ARM64 JNI cdylib, ARMv8.0-A baseline) on Windows/Linux."""

import os
import platform
import shutil
import struct
import subprocess
import sys
import tempfile


def find_ndk_llvm_bin() -> str:
    candidates = []
    for env_key in ("ANDROID_NDK_HOME", "ANDROID_NDK_ROOT", "NDK_HOME"):
        val = os.environ.get(env_key)
        if val and os.path.isdir(val):
            candidates.append(val)

    local_app = os.environ.get("LOCALAPPDATA", "")
    home = os.path.expanduser("~")
    sdk_roots = [
        os.path.join(local_app, "Android", "Sdk", "ndk"),
        os.path.join(home, "Android", "Sdk", "ndk"),
        os.path.join(home, "Library", "Android", "sdk", "ndk"),
        "/opt/android-sdk/ndk",
    ]
    for root in sdk_roots:
        if os.path.isdir(root):
            for sub in sorted(os.listdir(root)):
                full = os.path.join(root, sub)
                if os.path.isdir(full):
                    candidates.append(full)

    for ndk in candidates:
        prebuilt = os.path.join(ndk, "toolchains", "llvm", "prebuilt")
        if not os.path.isdir(prebuilt):
            continue
        for host_dir in os.listdir(prebuilt):
            bin_dir = os.path.join(prebuilt, host_dir, "bin")
            if os.path.isdir(bin_dir):
                return bin_dir
    raise RuntimeError("Android NDK LLVM toolchain not found")


def inspect_elf(path: str):
    data = open(path, "rb").read()
    assert data[:4] == b"\x7fELF", "Output is not an ELF binary"
    ei_class, ei_data = data[4], data[5]
    assert ei_class == 2 and ei_data == 1, "Expected 64-bit little-endian ELF"
    e_type, e_machine = struct.unpack_from("<HH", data, 0x10)
    assert e_machine == 0xB7, f"Expected EM_AARCH64 (0xB7), got {hex(e_machine)}"
    print(f"[libca_bootstrap] Verified ELF64 EM_AARCH64 ({len(data) / 1024.0:.1f} KB, e_type={e_type})")


def main():
    base_dir = os.path.dirname(os.path.abspath(__file__))
    src_dir = os.path.join(base_dir, "src")
    prebuilt_dir = os.path.join(base_dir, "prebuilt", "arm64-v8a")
    libzstd = os.path.join(prebuilt_dir, "libzstd.so")
    jni_shim_c = os.path.join(src_dir, "jni_shim.c")
    lib_rs = os.path.join(src_dir, "lib.rs")
    out_so = os.path.join(prebuilt_dir, "libca_bootstrap.so")

    assert os.path.isfile(libzstd), f"Missing {libzstd}"
    ndk_bin = find_ndk_llvm_bin()
    is_win = platform.system().lower().startswith("win")
    exe_ext = ".exe" if is_win else ""

    # Invoke clang.exe directly with --target=aarch64-linux-android28 to avoid cmd.exe
    # mangling `-Wl,--version-script=...` inside .cmd wrapper scripts on Windows.
    clang = os.path.join(ndk_bin, f"clang{exe_ext}")
    assert os.path.isfile(clang), f"Missing NDK clang binary: {clang}"
    target_triple = "aarch64-linux-android28"

    env = os.environ.copy()
    cargo_bin = os.path.join(os.path.expanduser("~"), ".cargo", "bin")
    env["PATH"] = os.pathsep.join([p for p in (cargo_bin, ndk_bin) if os.path.isdir(p)] + [env.get("PATH", "")])
    rustc = shutil.which("rustc", path=env["PATH"]) or "rustc"

    with tempfile.TemporaryDirectory(prefix="vk-boot-") as work:
        work_zstd = os.path.join(work, "libzstd.so")
        shutil.copy2(libzstd, work_zstd)
        jni_obj = os.path.join(work, "jni_shim.o")

        print(f"[libca_bootstrap] Compiling jni_shim.c with {clang} ({target_triple})")
        subprocess.check_call(
            [
                clang,
                f"--target={target_triple}",
                "-O3", "-fPIC", "-Wall", "-Wextra", "-Werror",
                "-c", jni_shim_c,
                "-o", jni_obj,
            ],
            env=env,
        )

        home_dir = os.path.expanduser("~")
        remap_args = []
        for src_p, dst_p in ((base_dir, "/src/rust-bootstrap"), (home_dir, "/builder")):
            remap_args.extend(["--remap-path-prefix", f"{src_p}={dst_p}"])
            if len(src_p) >= 2 and src_p[1] == ":":
                alt = (src_p[0].swapcase()) + src_p[1:]
                if alt != src_p:
                    remap_args.extend(["--remap-path-prefix", f"{alt}={dst_p}"])

        print("[libca_bootstrap] Compiling lib.rs -> libca_bootstrap.so (aarch64-linux-android)")
        subprocess.check_call(
            [
                rustc,
                "--edition", "2021",
                "--crate-type", "cdylib",
                "--target", "aarch64-linux-android",
                "-C", f"linker={clang}",
                "-C", f"link-arg=--target={target_triple}",
                "-C", "opt-level=3",
                "-C", "codegen-units=1",
                "-C", "lto=fat",
                "-C", "target-feature=-lse",
                "-C", "strip=symbols",
                "-C", f"link-arg={jni_obj}",
                "-C", "link-arg=-Wl,-soname,libca_bootstrap.so",
                "-L", f"native={work}",
                *remap_args,
                lib_rs,
                "-o", out_so,
            ],
            env=env,
        )

    inspect_elf(out_so)
    print(f"[libca_bootstrap] Built -> {out_so}")


if __name__ == "__main__":
    sys.exit(main() or 0)
