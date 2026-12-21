use crate::env_util::{
    build_http_agent, detect_app_pkg, is_executable, resolve_files_dir, resolve_prefix,
    set_mode_exec, sync_runtime_bridges,
};
use crate::pkg;
use flate2::read::{DeflateDecoder, GzDecoder};
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const AGY_MANIFEST_URL: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/android_arm64.json";
const OPENCODE_ANDROID_LATEST_URL: &str =
    "https://api.github.com/repos/Yhoanes/opencode-android/releases/latest";
const CODEX_ANDROID_LATEST_URL: &str =
    "https://api.github.com/repos/Yhoanes/codex-android/releases/latest";
const CODEX_UPSTREAM_LATEST_URL: &str =
    "https://api.github.com/repos/openai/codex/releases/latest";

fn emit_progress(cur: u64, total: u64, label: &str) {
    eprintln!("pkg: progress: {}/{} {}", cur, total, label);
}

struct ProgressReader<R> {
    inner: R,
    total: u64,
    got: u64,
    last_emit: u64,
    label: String,
}

impl<R: Read> ProgressReader<R> {
    fn new(inner: R, total: u64, label: impl Into<String>) -> Self {
        let label = label.into();
        emit_progress(0, total, &label);
        Self {
            inner,
            total,
            got: 0,
            last_emit: 0,
            label,
        }
    }
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.got += n as u64;
            if self.got - self.last_emit >= 131_072 || (self.total > 0 && self.got >= self.total) {
                self.last_emit = self.got;
                emit_progress(self.got, self.total, &self.label);
            }
        }
        Ok(n)
    }
}

fn stream_download(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    label: &str,
    check_sha512: Option<&str>,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let resp = agent
        .get(url)
        .set("User-Agent", "CraftAnything-Android/0.7.0")
        .call()
        .map_err(|e| format!("Network error fetching {}: {}", label, e))?;

    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let tmp = dest.with_extension("part");
    let mut out =
        fs::File::create(&tmp).map_err(|e| format!("Cannot create {}: {}", tmp.display(), e))?;
    let mut reader = ProgressReader::new(resp.into_reader(), total, label);
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 65536];

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Download interrupted for {}: {}", label, e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Disk write error: {}", e))?;
        if check_sha512.is_some() {
            hasher.update(&buf[..n]);
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);

    if let Some(expected_hex) = check_sha512 {
        let actual_hex = hex::encode(hasher.finalize());
        if !actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
            let _ = fs::remove_file(&tmp);
            return Err(format!(
                "SHA-512 mismatch for {} (expected {}, got {})",
                label,
                &expected_hex[..expected_hex.len().min(16)],
                &actual_hex[..16]
            ));
        }
    }

    let _ = fs::remove_file(dest);
    fs::rename(&tmp, dest).map_err(|e| format!("Rename failed: {}", e))?;
    Ok(())
}

/// Validates that `path` is a 64-bit little-endian ARM64 (`EM_AARCH64=183`) ELF binary AND that
/// its `PT_INTERP` (if dynamically linked) actually exists on Android (`/system/bin/linker64`),
/// rejecting desktop `/lib/ld-musl-*` or `/lib/ld-linux-*` binaries up front.
fn verify_arm64_elf(path: &Path, label: &str) -> Result<(), String> {
    let mut f = fs::File::open(path).map_err(|e| format!("{}: {}", label, e))?;
    let mut hdr = [0u8; 4096];
    let n = f
        .read(&mut hdr)
        .map_err(|e| format!("Cannot read {}: {}", label, e))?;
    if n < 64 {
        return Err(format!("{} is truncated (not a valid ELF64 binary)", label));
    }
    if &hdr[0..4] != b"\x7fELF" {
        return Err(format!("{} does not have a valid ELF header", label));
    }
    if hdr[4] != 2 || hdr[5] != 1 {
        return Err(format!("{} is not a 64-bit little-endian ELF binary", label));
    }
    let machine = u16::from_le_bytes([hdr[18], hdr[19]]);
    if machine != 183 {
        return Err(format!(
            "{} is not an ARM64 (EM_AARCH64=183) binary (got machine={})",
            label, machine
        ));
    }
    let phoff = u64::from_le_bytes([
        hdr[32], hdr[33], hdr[34], hdr[35], hdr[36], hdr[37], hdr[38], hdr[39],
    ]) as usize;
    let phentsize = u16::from_le_bytes([hdr[54], hdr[55]]) as usize;
    let phnum = u16::from_le_bytes([hdr[56], hdr[57]]) as usize;
    if phentsize >= 56 && phnum <= 64 {
        for i in 0..phnum {
            let off = phoff.saturating_add(i.saturating_mul(phentsize));
            if off + 56 > n {
                break;
            }
            let p_type = u32::from_le_bytes([hdr[off], hdr[off + 1], hdr[off + 2], hdr[off + 3]]);
            if p_type == 3 {
                // PT_INTERP
                let p_offset = u64::from_le_bytes([
                    hdr[off + 8],
                    hdr[off + 9],
                    hdr[off + 10],
                    hdr[off + 11],
                    hdr[off + 12],
                    hdr[off + 13],
                    hdr[off + 14],
                    hdr[off + 15],
                ]) as usize;
                let p_filesz = u64::from_le_bytes([
                    hdr[off + 32],
                    hdr[off + 33],
                    hdr[off + 34],
                    hdr[off + 35],
                    hdr[off + 36],
                    hdr[off + 37],
                    hdr[off + 38],
                    hdr[off + 39],
                ]) as usize;
                let ilen = p_filesz.min(256);
                let mut interp_bytes = vec![0u8; ilen];
                if p_offset + ilen <= n {
                    interp_bytes.copy_from_slice(&hdr[p_offset..p_offset + ilen]);
                } else if f.seek(SeekFrom::Start(p_offset as u64)).is_ok() {
                    let _ = f.read_exact(&mut interp_bytes);
                }
                let end = interp_bytes
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(interp_bytes.len());
                let interp = String::from_utf8_lossy(&interp_bytes[..end]).into_owned();
                if !interp.is_empty()
                    && interp != "/system/bin/linker64"
                    && !Path::new(&interp).exists()
                {
                    return Err(format!(
                        "{} uses incompatible dynamic linker '{}' (Android requires static ARM64 or /system/bin/linker64)",
                        label, interp
                    ));
                }
            }
        }
    }
    Ok(())
}

fn verify_cli_runs(wrapper_path: &Path, label: &str) -> Result<(), String> {
    let out = Command::new(wrapper_path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to start {} --version: {}", label, e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = stderr
            .lines()
            .chain(stdout.lines())
            .find(|l| !l.trim().is_empty())
            .unwrap_or("non-zero exit");
        return Err(format!(
            "{} --version failed ({}): {}",
            label, out.status, detail
        ));
    }
    Ok(())
}

fn extract_largest_binary_from_targz(archive_path: &Path, dest_bin: &Path) -> Result<(), String> {
    let f = fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let gz = GzDecoder::new(f);
    let mut archive = tar::Archive::new(gz);
    let entries = archive.entries().map_err(|e| e.to_string())?;

    let tmp_out = dest_bin.with_extension("extract.tmp");
    let mut best_size: u64 = 0;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| e.to_string())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let size = entry.header().size().unwrap_or(0);
        if size > best_size && size > 1024 * 1024 {
            let mut out = fs::File::create(&tmp_out).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            best_size = size;
        }
    }

    if best_size == 0 {
        return Err("No ARM64 binary found inside archive".to_string());
    }
    let _ = fs::remove_file(dest_bin);
    fs::rename(&tmp_out, dest_bin).map_err(|e| e.to_string())?;
    set_mode_exec(dest_bin);
    Ok(())
}

fn write_wrapper(path: &Path, content: &str) -> Result<(), String> {
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    fs::write(path, content.as_bytes()).map_err(|e| e.to_string())?;
    set_mode_exec(path);
    Ok(())
}

fn make_bionic_env_header(prefix: &Path, files_dir: &Path) -> String {
    let cert = prefix.join("etc/tls/cert.pem");
    let xdg = files_dir.join("runtime/bin/xdg-open");
    format!(
        "#!/system/bin/sh\n\
         export HOME=\"{home}\"\n\
         export PREFIX=\"{prefix}\"\n\
         export TERMUX_VERSION=\"0.118.1\"\n\
         export TMPDIR=\"{prefix}/tmp\"\n\
         export TEMP=\"{prefix}/tmp\"\n\
         export TMP=\"{prefix}/tmp\"\n\
         export XDG_CONFIG_HOME=\"{home}/.config\"\n\
         export XDG_DATA_HOME=\"{home}/.local/share\"\n\
         export XDG_STATE_HOME=\"{home}/.local/state\"\n\
         export XDG_CACHE_HOME=\"{home}/.cache\"\n\
         export SSL_CERT_FILE=\"{cert}\"\n\
         export CURL_CA_BUNDLE=\"{cert}\"\n\
         export NODE_EXTRA_CA_CERTS=\"{cert}\"\n\
         export BROWSER=\"{xdg}\"\n\
         export PATH=\"{prefix}/bin:{home}/runtime/bin:{home}/.local/bin:/system/bin\"\n\
         if [ -f \"{prefix}/lib/libca-go-dns.so\" ]; then\n\
           export LD_PRELOAD=\"{prefix}/lib/libca-go-dns.so\"\n\
         else\n\
           unset LD_PRELOAD\n\
         fi\n\
         export LD_LIBRARY_PATH=\"{prefix}/lib\"\n\
         mkdir -p \"$TMPDIR\" \"$XDG_CONFIG_HOME\" \"$XDG_DATA_HOME\" \"$XDG_STATE_HOME\" \"$XDG_CACHE_HOME\" 2>/dev/null || true\n",
        home = files_dir.display(),
        prefix = prefix.display(),
        cert = cert.display(),
        xdg = xdg.display(),
    )
}

fn install_antigravity(prefix: &Path, files_dir: &Path, http: &ureq::Agent) -> Result<(), String> {
    eprintln!("pkg: extract: 1/3 antigravity-manifest");
    let resp = http
        .get(AGY_MANIFEST_URL)
        .set("User-Agent", "CraftAnything-Android/0.7.0")
        .call()
        .map_err(|e| format!("Cannot query Antigravity Android manifest: {}", e))?;
    let body = resp.into_string().map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let url = json
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "Antigravity manifest missing url".to_string())?;
    let sha512 = json
        .get("sha512")
        .and_then(Value::as_str)
        .ok_or_else(|| "Antigravity manifest missing sha512".to_string())?;
    let version = json.get("version").and_then(Value::as_str).unwrap_or("latest");

    let staging = prefix.join("tmp/agy_android_arm64.tar.gz");
    stream_download(
        http,
        url,
        &staging,
        &format!("antigravity-{}", version),
        Some(sha512),
    )?;

    eprintln!("pkg: extract: 2/3 antigravity-unpack");
    let real_bin = prefix.join("bin/agy.elf");
    let res = extract_largest_binary_from_targz(&staging, &real_bin);
    let _ = fs::remove_file(&staging);
    res?;
    verify_arm64_elf(&real_bin, "Antigravity (agy)")?;

    eprintln!("pkg: extract: 3/3 antigravity-configure");
    let mut wrapper = make_bionic_env_header(prefix, files_dir);
    wrapper.push_str("mkdir -p \"$HOME/.gemini\" 2>/dev/null || true\n");
    wrapper.push_str(&format!("exec \"{}\" \"$@\"\n", real_bin.display()));
    let agy_bin = prefix.join("bin/agy");
    write_wrapper(&agy_bin, &wrapper)?;
    write_wrapper(&prefix.join("bin/antigravity"), &wrapper)?;
    verify_cli_runs(&agy_bin, "Antigravity (agy)")?;
    Ok(())
}

#[derive(Clone, Copy)]
struct ZipSlice {
    method: u16,
    data_offset: u64,
    compressed_size: u64,
}

fn parse_zip_cd_for_entry(
    total_size: u64,
    entry_name: &str,
    mut fetch_range: impl FnMut(u64, u64) -> Result<Vec<u8>, String>,
) -> Result<ZipSlice, String> {
    let tail_len = total_size.min(65557);
    let tail_start = total_size - tail_len;
    let tail = fetch_range(tail_start, tail_len)?;
    let eocd_pos = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| "ZIP End-of-Central-Directory not found".to_string())?;
    if eocd_pos + 22 > tail.len() {
        return Err("Truncated ZIP EOCD record".to_string());
    }
    let cd_size = u32::from_le_bytes([
        tail[eocd_pos + 12],
        tail[eocd_pos + 13],
        tail[eocd_pos + 14],
        tail[eocd_pos + 15],
    ]) as u64;
    let cd_off = u32::from_le_bytes([
        tail[eocd_pos + 16],
        tail[eocd_pos + 17],
        tail[eocd_pos + 18],
        tail[eocd_pos + 19],
    ]) as u64;
    if cd_size == 0 || cd_off + cd_size > total_size {
        return Err("Invalid ZIP Central Directory bounds".to_string());
    }
    let cd = fetch_range(cd_off, cd_size)?;
    let mut pos = 0usize;
    while pos + 46 <= cd.len() && &cd[pos..pos + 4] == b"PK\x01\x02" {
        let method = u16::from_le_bytes([cd[pos + 10], cd[pos + 11]]);
        let csize = u32::from_le_bytes([cd[pos + 20], cd[pos + 21], cd[pos + 22], cd[pos + 23]]) as u64;
        let nlen = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let elen = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let clen = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let lhoff = u32::from_le_bytes([cd[pos + 42], cd[pos + 43], cd[pos + 44], cd[pos + 45]]) as u64;
        if pos + 46 + nlen > cd.len() {
            break;
        }
        let name = std::str::from_utf8(&cd[pos + 46..pos + 46 + nlen]).unwrap_or("");
        if name == entry_name {
            let lhdr = fetch_range(lhoff, 30)?;
            if lhdr.len() < 30 || &lhdr[0..4] != b"PK\x03\x04" {
                return Err(format!("Invalid ZIP local header for {}", entry_name));
            }
            let lnlen = u16::from_le_bytes([lhdr[26], lhdr[27]]) as u64;
            let lelen = u16::from_le_bytes([lhdr[28], lhdr[29]]) as u64;
            return Ok(ZipSlice {
                method,
                data_offset: lhoff + 30 + lnlen + lelen,
                compressed_size: csize,
            });
        }
        pos += 46 + nlen + elen + clen;
    }
    Err(format!("Entry '{}' not found inside APK archive", entry_name))
}

fn find_local_sibling_apk(packages: &[&str]) -> Option<PathBuf> {
    for pkg_name in packages {
        if let Ok(out) = Command::new("/system/bin/pm")
            .args(["path", pkg_name])
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(p) = line.trim().strip_prefix("package:") {
                        let path = PathBuf::from(p.trim());
                        if path.is_file() {
                            return Some(path);
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_latest_github_apk_asset(http: &ureq::Agent, api_url: &str) -> Result<(String, String, u64), String> {
    let resp = http
        .get(api_url)
        .set("User-Agent", "CraftAnything-Android/0.7.0")
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("GitHub release query failed: {}", e))?;
    let body = resp.into_string().map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let tag = json
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("latest")
        .to_string();
    let assets = json
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "GitHub release contains no assets".to_string())?;
    for a in assets {
        let name = a.get("name").and_then(Value::as_str).unwrap_or("");
        if name.ends_with(".apk") && !name.contains("Dev") {
            let url = a
                .get("browser_download_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing browser_download_url".to_string())?;
            let size = a.get("size").and_then(Value::as_u64).unwrap_or(0);
            if size > 1024 * 1024 {
                return Ok((tag, url.to_string(), size));
            }
        }
    }
    Err("No production ARM64 APK asset found in latest release".to_string())
}

fn open_apk_entry_stream<'a>(
    http: &'a ureq::Agent,
    sibling_pkgs: &[&str],
    api_url: &str,
    entry_name: &str,
    label_prefix: &str,
) -> Result<Box<dyn Read + 'a>, String> {
    if let Some(local_apk) = find_local_sibling_apk(sibling_pkgs) {
        if let Ok(meta) = fs::metadata(&local_apk) {
            let total = meta.len();
            if let Ok(mut f) = fs::File::open(&local_apk) {
                let slice_res = parse_zip_cd_for_entry(total, entry_name, |start, len| {
                    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
                    let mut buf = vec![0u8; len as usize];
                    f.read_exact(&mut buf).map_err(|e| e.to_string())?;
                    Ok(buf)
                });
                if let Ok(slice) = slice_res {
                    if f.seek(SeekFrom::Start(slice.data_offset)).is_ok() {
                        let limited = f.take(slice.compressed_size);
                        let prog = ProgressReader::new(
                            limited,
                            slice.compressed_size,
                            format!("{}-local", label_prefix),
                        );
                        return match slice.method {
                            0 => Ok(Box::new(prog)),
                            8 => Ok(Box::new(DeflateDecoder::new(prog))),
                            m => Err(format!("Unsupported ZIP compression method {}", m)),
                        };
                    }
                }
            }
        }
    }

    let (tag, apk_url, total_size) = find_latest_github_apk_asset(http, api_url)?;
    let slice = parse_zip_cd_for_entry(total_size, entry_name, |start, len| {
        let end = start + len - 1;
        let resp = http
            .get(&apk_url)
            .set("User-Agent", "CraftAnything-Android/0.7.0")
            .set("Range", &format!("bytes={}-{}", start, end))
            .call()
            .map_err(|e| format!("HTTP Range error: {}", e))?;
        let mut out = Vec::with_capacity(len as usize);
        resp.into_reader()
            .take(len)
            .read_to_end(&mut out)
            .map_err(|e| format!("HTTP Range read error: {}", e))?;
        Ok(out)
    })?;

    let end = slice.data_offset + slice.compressed_size - 1;
    let resp = http
        .get(&apk_url)
        .set("User-Agent", "CraftAnything-Android/0.7.0")
        .set("Range", &format!("bytes={}-{}", slice.data_offset, end))
        .call()
        .map_err(|e| format!("Failed to stream {} from {}: {}", entry_name, tag, e))?;
    let limited = resp.into_reader().take(slice.compressed_size);
    let prog = ProgressReader::new(
        limited,
        slice.compressed_size,
        format!("{}-{}", label_prefix, tag),
    );
    match slice.method {
        0 => Ok(Box::new(prog)),
        8 => Ok(Box::new(DeflateDecoder::new(prog))),
        m => Err(format!("Unsupported ZIP compression method {}", m)),
    }
}

/// Installs Pure Android Bionic (`/system/bin/linker64`) OpenCode V2 (`opencode run --standalone`).
fn install_opencode(prefix: &Path, files_dir: &Path, http: &ureq::Agent) -> Result<(), String> {
    eprintln!("pkg: extract: 1/3 opencode-v2-bionic");
    let mut stream = open_apk_entry_stream(
        http,
        &["com.oc.ide", "com.oc.dev"],
        OPENCODE_ANDROID_LATEST_URL,
        "assets/runtime/bin/opencode",
        "opencode",
    )?;
    let real_bin = prefix.join("bin/opencode.elf");
    let tmp_bin = prefix.join("bin/opencode.elf.part");
    let mut out = fs::File::create(&tmp_bin)
        .map_err(|e| format!("Cannot create {}: {}", tmp_bin.display(), e))?;
    std::io::copy(&mut stream, &mut out)
        .map_err(|e| format!("Failed streaming OpenCode V2 binary: {}", e))?;
    out.flush().map_err(|e| e.to_string())?;
    drop(out);

    eprintln!("pkg: extract: 2/3 opencode-verify");
    let _ = fs::remove_file(&real_bin);
    fs::rename(&tmp_bin, &real_bin).map_err(|e| e.to_string())?;
    set_mode_exec(&real_bin);
    verify_arm64_elf(&real_bin, "OpenCode V2")?;

    eprintln!("pkg: extract: 3/3 opencode-configure");
    let mut wrapper = make_bionic_env_header(prefix, files_dir);
    wrapper.push_str(&format!("exec \"{}\" \"$@\"\n", real_bin.display()));
    let opencode_bin = prefix.join("bin/opencode");
    write_wrapper(&opencode_bin, &wrapper)?;
    verify_cli_runs(&opencode_bin, "OpenCode V2")?;
    Ok(())
}

fn copy_stream_rewriting_10byte_pkg(
    mut reader: impl Read,
    mut writer: impl Write,
    src_pkg: &[u8; 10],
    dst_pkg: &[u8; 10],
) -> Result<u64, String> {
    let mut carry = Vec::<u8>::with_capacity(16);
    let mut chunk = vec![0u8; 256 * 1024];
    let mut total_written: u64 = 0;

    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| format!("Stream read error: {}", e))?;
        if n == 0 {
            if !carry.is_empty() {
                let patched = replace_10byte(&carry, src_pkg, dst_pkg);
                writer
                    .write_all(&patched)
                    .map_err(|e| format!("Disk write error: {}", e))?;
                total_written += patched.len() as u64;
            }
            break;
        }
        let mut buf = Vec::with_capacity(carry.len() + n);
        buf.extend_from_slice(&carry);
        buf.extend_from_slice(&chunk[..n]);
        carry.clear();

        if buf.len() > 10 {
            let safe_end = buf.len() - 10;
            let patched = replace_10byte(&buf[..safe_end], src_pkg, dst_pkg);
            writer
                .write_all(&patched)
                .map_err(|e| format!("Disk write error: {}", e))?;
            total_written += patched.len() as u64;
            carry.extend_from_slice(&buf[safe_end..]);
        } else {
            carry.extend_from_slice(&buf);
        }
    }
    writer.flush().map_err(|e| e.to_string())?;
    Ok(total_written)
}

fn replace_10byte(haystack: &[u8], needle: &[u8; 10], replacement: &[u8; 10]) -> Vec<u8> {
    if needle == replacement || memchr::memmem::find(haystack, needle).is_none() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i + 10 <= haystack.len() {
        if &haystack[i..i + 10] == needle {
            out.extend_from_slice(replacement);
            i += 10;
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&haystack[i..]);
    out
}

fn find_github_asset_url(
    http: &ureq::Agent,
    api_url: &str,
    needle: &str,
) -> Result<(String, String), String> {
    let resp = http
        .get(api_url)
        .set("User-Agent", "CraftAnything-Android/0.7.0")
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("GitHub release query failed: {}", e))?;
    let body = resp.into_string().map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let tag = json
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("latest")
        .to_string();
    let assets = json
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "GitHub release contains no assets".to_string())?;
    for a in assets {
        let name = a.get("name").and_then(Value::as_str).unwrap_or("");
        if name == needle {
            if let Some(u) = a.get("browser_download_url").and_then(Value::as_str) {
                return Ok((tag, u.to_string()));
            }
        }
    }
    Err(format!("Asset '{}' not found in latest release", needle))
}

/// Installs Android-patched static ARM64 Codex (`Yhoanes/codex-android` with live Android DNS
/// `/data/data/<pkg>/files/etc/resolv.conf` relocation, falling back to `openai/codex` static musl).
fn install_codex(prefix: &Path, files_dir: &Path, http: &ureq::Agent) -> Result<(), String> {
    eprintln!("pkg: extract: 1/3 codex-release");
    let real_bin = prefix.join("bin/codex.elf");
    let tmp_bin = prefix.join("bin/codex.elf.part");
    let app_pkg = detect_app_pkg(files_dir);
    let dst_pkg: [u8; 10] = if app_pkg.len() == 10 {
        let mut arr = [0u8; 10];
        arr.copy_from_slice(app_pkg.as_bytes());
        arr
    } else {
        *b"com.ca.ide"
    };

    let extracted_android_build = (|| -> Result<(), String> {
        let stream = open_apk_entry_stream(
            http,
            &["com.ce.ide", "com.ce.dev"],
            CODEX_ANDROID_LATEST_URL,
            "assets/core-archive/codex-core.tar.gz",
            "codex",
        )?;
        let gz = GzDecoder::new(stream);
        let mut archive = tar::Archive::new(gz);
        let entries = archive.entries().map_err(|e| e.to_string())?;
        let mut found = false;
        for entry_res in entries {
            let entry = entry_res.map_err(|e| e.to_string())?;
            let path_str = entry
                .path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            if entry.header().entry_type().is_file() && path_str.ends_with("codex.elf") {
                let mut out = fs::File::create(&tmp_bin).map_err(|e| e.to_string())?;
                let written = copy_stream_rewriting_10byte_pkg(
                    entry,
                    &mut out,
                    b"com.ce.ide",
                    &dst_pkg,
                )?;
                if written > 1024 * 1024 {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Err("codex.elf not found inside codex-core.tar.gz".to_string());
        }
        Ok(())
    })();

    if extracted_android_build.is_err() {
        let (tag, url) = find_github_asset_url(
            http,
            CODEX_UPSTREAM_LATEST_URL,
            "codex-aarch64-unknown-linux-musl.tar.gz",
        )?;
        let staging = prefix.join("tmp/codex.tar.gz");
        stream_download(http, &url, &staging, &format!("codex-{}", tag), None)?;
        let res = extract_largest_binary_from_targz(&staging, &tmp_bin);
        let _ = fs::remove_file(&staging);
        res?;
    }

    eprintln!("pkg: extract: 2/3 codex-verify");
    let _ = fs::remove_file(&real_bin);
    fs::rename(&tmp_bin, &real_bin).map_err(|e| e.to_string())?;
    set_mode_exec(&real_bin);
    verify_arm64_elf(&real_bin, "Codex")?;

    eprintln!("pkg: extract: 3/3 codex-configure");
    let home_etc = files_dir.join("etc");
    let _ = fs::create_dir_all(&home_etc);
    if prefix.join("etc/resolv.conf").is_file() {
        let _ = fs::copy(prefix.join("etc/resolv.conf"), home_etc.join("resolv.conf"));
    } else {
        let _ = fs::write(
            home_etc.join("resolv.conf"),
            b"nameserver 1.1.1.1\nnameserver 8.8.8.8\n",
        );
    }

    let cert = prefix.join("etc/tls/cert.pem");
    let xdg = files_dir.join("runtime/bin/xdg-open");
    // Static musl ARM64 binary: must NOT preload Bionic .so libraries, and syncs $HOME/etc/resolv.conf
    // from $PREFIX/etc/resolv.conf on each invocation so DNS stays current across Wi-Fi changes.
    let wrapper = format!(
        "#!/system/bin/sh\n\
         unset LD_PRELOAD\n\
         unset LD_LIBRARY_PATH\n\
         export HOME=\"{home}\"\n\
         export PREFIX=\"{prefix}\"\n\
         export TMPDIR=\"{prefix}/tmp\"\n\
         export SSL_CERT_FILE=\"{cert}\"\n\
         export CURL_CA_BUNDLE=\"{cert}\"\n\
         export BROWSER=\"{xdg}\"\n\
         export CODEX_HOME=\"$HOME/.codex\"\n\
         export PATH=\"{prefix}/bin:{home}/runtime/bin:{home}/.local/bin:/system/bin\"\n\
         /system/bin/mkdir -p \"$TMPDIR\" \"$CODEX_HOME\" \"$HOME/etc\" 2>/dev/null || true\n\
         if [ -f \"{prefix}/etc/resolv.conf\" ]; then\n\
           /system/bin/cp -f \"{prefix}/etc/resolv.conf\" \"$HOME/etc/resolv.conf\" 2>/dev/null || true\n\
         fi\n\
         exec \"{real}\" \"$@\"\n",
        home = files_dir.display(),
        prefix = prefix.display(),
        cert = cert.display(),
        xdg = xdg.display(),
        real = real_bin.display(),
    );
    let codex_bin = prefix.join("bin/codex");
    write_wrapper(&codex_bin, &wrapper)?;
    verify_cli_runs(&codex_bin, "Codex")?;
    Ok(())
}

fn find_npm_cli_js(prefix: &Path) -> Option<PathBuf> {
    let candidates = [
        prefix.join("lib/node_modules/npm/bin/npm-cli.js"),
        prefix.join("share/npm/bin/npm-cli.js"),
        prefix.join("libexec/npm/bin/npm-cli.js"),
    ];
    for c in &candidates {
        if c.is_file() {
            return Some(c.clone());
        }
    }
    None
}

fn bionic_node_runs(prefix: &Path) -> bool {
    let node = prefix.join("bin/node");
    if !is_executable(&node) {
        return false;
    }
    Command::new(&node)
        .arg("--version")
        .env("LD_LIBRARY_PATH", prefix.join("lib"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn ensure_bionic_nodejs(prefix: &Path) -> Result<PathBuf, String> {
    if bionic_node_runs(prefix) {
        if let Some(cli_js) = find_npm_cli_js(prefix) {
            return Ok(cli_js);
        }
    }
    let _ = pkg::run(&["update".to_string()]);
    let code = pkg::run(&[
        "install".to_string(),
        "-y".to_string(),
        "openssl3".to_string(),
        "openssl".to_string(),
        "nodejs".to_string(),
        "npm".to_string(),
    ]);
    if code != 0 || !bionic_node_runs(prefix) {
        return Err("Failed to install or link Bionic Node.js runtime via pkg".to_string());
    }
    find_npm_cli_js(prefix)
        .ok_or_else(|| "Bionic Node.js installed, but npm-cli.js was not found".to_string())
}

fn resolve_installed_npm_entry_js(
    prefix: &Path,
    pkg_dir_rel: &str,
    bin_name: &str,
) -> Result<PathBuf, String> {
    let pkg_dir = prefix.join("lib/node_modules").join(pkg_dir_rel);
    let pkg_json_path = pkg_dir.join("package.json");
    let raw = fs::read_to_string(&pkg_json_path).map_err(|e| {
        format!(
            "Cannot read installed {}: {}",
            pkg_json_path.display(),
            e
        )
    })?;
    let json: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let rel = match json.get("bin") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Object(map)) => map
            .get(bin_name)
            .and_then(Value::as_str)
            .or_else(|| map.values().find_map(Value::as_str)),
        _ => None,
    }
    .ok_or_else(|| format!("{} package.json has no bin entry", pkg_dir_rel))?;

    let entry = pkg_dir.join(rel.trim_start_matches("./"));
    if !entry.is_file() {
        return Err(format!(
            "Installed JS entrypoint {} was not found",
            entry.display()
        ));
    }
    Ok(entry)
}

fn install_npm_agent(
    prefix: &Path,
    files_dir: &Path,
    npm_spec: &str,
    pkg_dir_rel: &str,
    bin_name: &str,
) -> Result<(), String> {
    let npm_cli_js = ensure_bionic_nodejs(prefix)?;
    eprintln!("pkg: extract: 1/3 {}-npm", bin_name);
    let cert = prefix.join("etc/tls/cert.pem");
    let xdg = files_dir.join("runtime/bin/xdg-open");
    let sh = if prefix.join("bin/sh").is_file() {
        prefix.join("bin/sh")
    } else {
        PathBuf::from("/system/bin/sh")
    };

    let mut cmd = Command::new(prefix.join("bin/node"));
    cmd.arg(&npm_cli_js)
        .args([
            "install",
            "-g",
            "--prefix",
            &prefix.display().to_string(),
            "--ignore-scripts",
            "--omit=optional",
            "--no-audit",
            "--no-fund",
            npm_spec,
        ])
        .env("HOME", files_dir)
        .env("PREFIX", prefix)
        .env("TMPDIR", prefix.join("tmp"))
        .env("npm_config_script_shell", &sh)
        .env("npm_config_cache", files_dir.join(".cache/npm"))
        .env("SSL_CERT_FILE", &cert)
        .env("NODE_EXTRA_CA_CERTS", &cert)
        .env("CURL_CA_BUNDLE", &cert)
        .env("BROWSER", &xdg)
        .env("LD_LIBRARY_PATH", prefix.join("lib"))
        .env(
            "PATH",
            format!(
                "{}:{}:/system/bin",
                prefix.join("bin").display(),
                files_dir.join("runtime/bin").display()
            ),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    let preload_dns = prefix.join("lib/libca-go-dns.so");
    let preload_exec = prefix.join("lib/libtermux-exec.so");
    if preload_dns.is_file() && preload_exec.is_file() {
        cmd.env(
            "LD_PRELOAD",
            format!("{}:{}", preload_dns.display(), preload_exec.display()),
        );
    } else if preload_dns.is_file() {
        cmd.env("LD_PRELOAD", preload_dns);
    }

    let status = cmd
        .status()
        .map_err(|e| format!("Failed to launch npm for {}: {}", npm_spec, e))?;
    if !status.success() {
        return Err(format!("npm install {} exited with {}", npm_spec, status));
    }

    eprintln!("pkg: extract: 2/3 {}-shim", bin_name);
    let entry_js = resolve_installed_npm_entry_js(prefix, pkg_dir_rel, bin_name)?;
    let installed_bin = prefix.join("bin").join(bin_name);
    // Remove npm's #!/usr/bin/env node symlink first so we don't overwrite the JS bundle itself!
    let _ = fs::remove_file(&installed_bin);

    let mut wrapper = make_bionic_env_header(prefix, files_dir);
    wrapper.push_str(&format!(
        "exec \"{}/bin/node\" \"--no-warnings\" \"{}\" \"$@\"\n",
        prefix.display(),
        entry_js.display()
    ));
    write_wrapper(&installed_bin, &wrapper)?;

    eprintln!("pkg: extract: 3/3 {}-verify", bin_name);
    verify_cli_runs(&installed_bin, bin_name)?;
    Ok(())
}

pub fn run(args: &[String]) -> i32 {
    let Some(agent_id) = args.first().map(|s| s.trim()) else {
        eprintln!(
            "Usage: ca-box agent-install <antigravity|claude-code|codex|gemini-cli|opencode|qwen-code>"
        );
        return 1;
    };
    let prefix = resolve_prefix();
    let files_dir = resolve_files_dir(&prefix);
    let _ = fs::create_dir_all(prefix.join("tmp"));
    let _ = fs::create_dir_all(prefix.join("bin"));
    let cert = prefix.join("etc/tls/cert.pem");
    let http = build_http_agent(cert.is_file().then_some(cert.as_path()), 900);

    let res = match agent_id {
        "antigravity" | "agy" => install_antigravity(&prefix, &files_dir, &http),
        "codex" => install_codex(&prefix, &files_dir, &http),
        "opencode" => install_opencode(&prefix, &files_dir, &http),
        // @anthropic-ai/claude-code@2.1.112 is the latest pure-JS cli.js release (2.1.353+ moved
        // to a desktop-only postinstall binary downloader that rejects process.platform === "android").
        "claude-code" | "claude" => install_npm_agent(
            &prefix,
            &files_dir,
            "@anthropic-ai/claude-code@2.1.112",
            "@anthropic-ai/claude-code",
            "claude",
        ),
        "gemini-cli" | "gemini" => install_npm_agent(
            &prefix,
            &files_dir,
            "@google/gemini-cli",
            "@google/gemini-cli",
            "gemini",
        ),
        "qwen-code" | "qwen" => install_npm_agent(
            &prefix,
            &files_dir,
            "@qwen-code/qwen-code",
            "@qwen-code/qwen-code",
            "qwen",
        ),
        other => Err(format!("Unsupported Android coding agent '{}'", other)),
    };

    match res {
        Ok(()) => {
            sync_runtime_bridges(&prefix);
            println!("ok: {}", agent_id);
            0
        }
        Err(err) => {
            eprintln!("error: {}", err);
            1
        }
    }
}
