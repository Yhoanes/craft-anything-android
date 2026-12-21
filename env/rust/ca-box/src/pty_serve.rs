#[cfg(unix)]
mod unix_pty {
    use crate::env_util::{resolve_files_dir, resolve_prefix};
    use regex::Regex;
    use serde_json::json;
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::io::FromRawFd;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const RING_CAP: usize = 512 * 1024;

    struct SharedPty {
        buf: Vec<u8>,
        base_offset: usize,
        oauth_url: Option<String>,
    }

    fn random_token() -> String {
        let mut raw = [0u8; 16];
        if let Ok(mut f) = File::open("/dev/urandom") {
            let _ = f.read_exact(&mut raw);
        }
        hex::encode(raw)
    }

    fn url_decode(s: &str) -> String {
        let mut out = Vec::with_capacity(s.len());
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'+' {
                out.push(b' ');
                i += 1;
            } else if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn query_param(query: &str, key: &str) -> Option<String> {
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == key {
                return Some(url_decode(v));
            }
        }
        None
    }

    const HTML_PAGE: &str = r###"<!DOCTYPE html>
<html lang="es">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>Terminal de Agente</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body {
    margin: 0; padding: 0; background: #0d0e11; color: #f2f1ee;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    display: flex; flex-direction: column; height: 100vh; overflow: hidden;
  }
  #oauth-bar {
    display: none; background: #16325c; border-bottom: 1px solid #29589e;
    padding: 8px 12px; align-items: center; justify-content: space-between; gap: 10px;
    font-family: system-ui, sans-serif; font-size: 13px;
  }
  #oauth-bar a {
    background: #2f74ff; color: #fff; text-decoration: none; padding: 7px 14px;
    border-radius: 6px; font-weight: 600; white-space: nowrap;
  }
  #screen {
    flex: 1; overflow-y: auto; overflow-x: auto; padding: 10px 12px; font-size: 13px; line-height: 1.4;
    white-space: pre-wrap; word-break: break-word; -webkit-overflow-scrolling: touch;
    overscroll-behavior: contain; touch-action: pan-y;
  }
  .cursor { display: inline-block; width: 7px; height: 14px; background: #74aaff; vertical-align: text-bottom; animation: blink 1s step-end infinite; }
  @keyframes blink { 50% { opacity: 0; } }
  #keys {
    display: flex; flex-wrap: wrap; gap: 6px; padding: 8px 10px;
    background: #141519; border-top: 1px solid #24262c;
  }
  button.k {
    background: #22242a; color: #f2f1ee; border: 1px solid #30333b;
    border-radius: 6px; padding: 8px 12px; font-size: 13px; font-weight: 500;
    cursor: pointer; touch-action: manipulation; user-select: none;
  }
  button.k:active { background: #2f74ff; border-color: #4d8aff; }
  button.k.primary { background: #1659c4; border-color: #3672eb; }
  #input-row {
    display: flex; gap: 6px; padding: 8px 10px; background: #101115; border-top: 1px solid #24262c;
  }
  #txt {
    flex: 1; background: #191b20; color: #f2f1ee; border: 1px solid #30333b;
    border-radius: 6px; padding: 9px 11px; font-size: 14px; outline: none;
  }
  #txt:focus { border-color: #4d8aff; }
</style>
</head>
<body>
<div id="oauth-bar">
  <span>Enlace de autenticación detectado:</span>
  <a id="oauth-link" href="#" target="_blank" rel="noopener">Abrir inicio de sesión</a>
</div>
<div id="screen"></div>
<div id="keys">
  <button class="k" onclick="sendSeq('\x1b[A')">▲</button>
  <button class="k" onclick="sendSeq('\x1b[B')">▼</button>
  <button class="k" onclick="sendSeq('\x1b[D')">◀</button>
  <button class="k" onclick="sendSeq('\x1b[C')">▶</button>
  <button class="k primary" onclick="sendSeq('\r')">Enter ↵</button>
  <button class="k" onclick="sendSeq('\x7f')">⌫</button>
  <button class="k" onclick="sendSeq(' ')">Espacio</button>
  <button class="k" onclick="sendSeq('\t')">Tab</button>
  <button class="k" onclick="sendSeq('\x1b')">Esc</button>
  <button class="k" onclick="sendSeq('1\r')">1</button>
  <button class="k" onclick="sendSeq('2\r')">2</button>
  <button class="k" onclick="sendSeq('y\r')">y</button>
  <button class="k" onclick="sendSeq('/login\r')">/login</button>
  <button class="k" onclick="sendSeq('/auth\r')">/auth</button>
  <button class="k" onclick="sendSeq('\x03')">Ctrl+C</button>
</div>
<div id="input-row">
  <input id="txt" type="text" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="Escribe texto, API key, código OAuth o comando y pulsa Enviar…">
  <button class="k primary" onclick="sendBox()">Enviar</button>
</div>
<script>
const TOKEN = new URLSearchParams(location.search).get('token') || '';
const COLS = 100, ROWS = 36;
const ANSI16 = [
  '#1b1c1f','#ff6259','#5bbf8f','#e0a23a','#5b8def','#c77dff','#4cc9f0','#d8d7d4',
  '#6c6d73','#ff857d','#7ce0ae','#f3be5c','#74aaff','#d9a1ff','#7ae0ff','#ffffff'
];
function makeGrid() {
  return Array.from({length: ROWS}, () => Array.from({length: COLS}, () => ({ch: ' ', fg: '', bold: false})));
}
let mainGrid = makeGrid(), altGrid = makeGrid(), useAlt = false;
let mainCx = 0, mainCy = 0, cx = 0, cy = 0;
let curFg = '', curBold = false;
let historyLines = [];
let offset = 0, parserState = 0, csi = '';
const screenEl = document.getElementById('screen');

function activeGrid() { return useAlt ? altGrid : mainGrid; }
function blankCell() { return {ch: ' ', fg: '', bold: false}; }
function blankRow() { return Array.from({length: COLS}, blankCell); }

function isPinnedToBottom() {
  return (screenEl.scrollHeight - screenEl.scrollTop - screenEl.clientHeight) < 42;
}

function escHtml(s) {
  return s.replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function rowToHtml(row) {
  let end = COLS - 1;
  while (end >= 0 && row[end].ch === ' ') end--;
  if (end < 0) return '';
  let html = '', spanFg = '', spanBold = false, buf = '';
  function flush() {
    if (!buf) return;
    if (!spanFg && !spanBold) html += escHtml(buf);
    else {
      let st = '';
      if (spanFg) st += 'color:' + spanFg + ';';
      if (spanBold) st += 'font-weight:700;';
      html += '<span style="' + st + '">' + escHtml(buf) + '</span>';
    }
    buf = '';
  }
  for (let i = 0; i <= end; i++) {
    const cell = row[i];
    if (cell.fg !== spanFg || cell.bold !== spanBold) {
      flush();
      spanFg = cell.fg;
      spanBold = cell.bold;
    }
    buf += cell.ch;
  }
  flush();
  return html;
}

function scrollUp() {
  const g = activeGrid();
  const topRow = g.shift();
  if (!useAlt) {
    const html = rowToHtml(topRow);
    if (html.length > 0 || historyLines.length > 0) {
      historyLines.push(html);
      if (historyLines.length > 350) historyLines.shift();
    }
  }
  g.push(blankRow());
}

function putChar(ch) {
  if (ch === '\r') { cx = 0; return; }
  if (ch === '\n') { cy++; if (cy >= ROWS) { cy = ROWS - 1; scrollUp(); } return; }
  if (ch === '\b') { if (cx > 0) cx--; return; }
  if (ch === '\t') { cx = Math.min(COLS - 1, (Math.floor(cx / 8) + 1) * 8); return; }
  if (ch.charCodeAt(0) < 32) return;
  if (cx >= COLS) { cx = 0; cy++; if (cy >= ROWS) { cy = ROWS - 1; scrollUp(); } }
  activeGrid()[cy][cx] = {ch, fg: curFg, bold: curBold};
  cx++;
}

function color256(n) {
  if (n < 16) return ANSI16[n] || '';
  if (n >= 232) { const v = 8 + (n - 232) * 10; return `rgb(${v},${v},${v})`; }
  const idx = n - 16;
  const r = Math.floor(idx / 36), g = Math.floor((idx % 36) / 6), b = idx % 6;
  const cv = x => x === 0 ? 0 : 55 + x * 40;
  return `rgb(${cv(r)},${cv(g)},${cv(b)})`;
}

function handleSgr(parts) {
  if (parts.length === 0) { curFg = ''; curBold = false; return; }
  for (let i = 0; i < parts.length; i++) {
    const p = parts[i];
    if (p === 0) { curFg = ''; curBold = false; }
    else if (p === 1) curBold = true;
    else if (p === 22) curBold = false;
    else if (p === 39) curFg = '';
    else if (p >= 30 && p <= 37) curFg = ANSI16[p - 30];
    else if (p >= 90 && p <= 97) curFg = ANSI16[8 + (p - 90)];
    else if (p === 38 && parts[i + 1] === 5 && i + 2 < parts.length) {
      curFg = color256(parts[i + 2]); i += 2;
    } else if (p === 38 && parts[i + 1] === 2 && i + 4 < parts.length) {
      curFg = `rgb(${parts[i+2]},${parts[i+3]},${parts[i+4]})`; i += 4;
    }
  }
}

function handleCsi(seq) {
  const cmd = seq[seq.length - 1];
  const priv = seq[0] === '?';
  const body = seq.slice(0, -1).replace(/^[?>=!]/, '');
  const parts = body ? body.split(';').map(x => parseInt(x || '0', 10)) : [];
  if (priv && (cmd === 'h' || cmd === 'l')) {
    if (parts.includes(1049) || parts.includes(1047) || parts.includes(47)) {
      if (cmd === 'h' && !useAlt) {
        mainCx = cx; mainCy = cy;
        altGrid = makeGrid(); cx = 0; cy = 0; useAlt = true;
      } else if (cmd === 'l' && useAlt) {
        useAlt = false; cx = mainCx; cy = mainCy;
      }
    }
    return;
  }
  if (cmd === 'm') { handleSgr(parts); return; }
  const g = activeGrid();
  const n = (parts[0] || 1);
  if (cmd === 'A') cy = Math.max(0, cy - Math.max(1, n));
  else if (cmd === 'B') cy = Math.min(ROWS - 1, cy + Math.max(1, n));
  else if (cmd === 'C') cx = Math.min(COLS - 1, cx + Math.max(1, n));
  else if (cmd === 'D') cx = Math.max(0, cx - Math.max(1, n));
  else if (cmd === 'G') cx = Math.min(COLS - 1, Math.max(0, (parts[0] || 1) - 1));
  else if (cmd === 'd') cy = Math.min(ROWS - 1, Math.max(0, (parts[0] || 1) - 1));
  else if (cmd === 'H' || cmd === 'f') {
    cy = Math.min(ROWS - 1, Math.max(0, (parts[0] || 1) - 1));
    cx = Math.min(COLS - 1, Math.max(0, (parts[1] || 1) - 1));
  } else if (cmd === 'J') {
    const mode = parts[0] || 0;
    if (mode === 2 || mode === 3) {
      for (let y = 0; y < ROWS; y++) g[y] = blankRow();
      if (mode === 3 && !useAlt) historyLines = [];
      cx = 0; cy = 0;
    } else if (mode === 0) {
      for (let x = cx; x < COLS; x++) g[cy][x] = blankCell();
      for (let y = cy + 1; y < ROWS; y++) g[y] = blankRow();
    }
  } else if (cmd === 'K') {
    const mode = parts[0] || 0;
    if (mode === 0) { for (let x = cx; x < COLS; x++) g[cy][x] = blankCell(); }
    else if (mode === 1) { for (let x = 0; x <= cx; x++) g[cy][x] = blankCell(); }
    else if (mode === 2) { g[cy] = blankRow(); }
  }
}

function feedText(str) {
  for (let i = 0; i < str.length; i++) {
    const c = str[i];
    if (parserState === 0) {
      if (c === '\x1b') parserState = 1;
      else putChar(c);
    } else if (parserState === 1) {
      if (c === '[') { parserState = 2; csi = ''; }
      else if (c === ']') { parserState = 3; }
      else if (c === '(' || c === ')') { parserState = 4; }
      else { parserState = 0; }
    } else if (parserState === 2) {
      csi += c;
      const code = c.charCodeAt(0);
      if (code >= 0x40 && code <= 0x7e) {
        handleCsi(csi);
        parserState = 0;
      }
    } else if (parserState === 3) {
      if (c === '\x07') parserState = 0;
      else if (c === '\x1b' && str[i + 1] === '\\') { i++; parserState = 0; }
    } else if (parserState === 4) {
      parserState = 0;
    }
  }
}

function render() {
  const stick = isPinnedToBottom();
  const g = activeGrid();
  const active = [];
  let lastNonEmpty = 0;
  for (let y = 0; y < ROWS; y++) {
    const lineHtml = rowToHtml(g[y]);
    active.push(lineHtml);
    if (lineHtml.length > 0 || y === cy) lastNonEmpty = y;
  }
  const visible = useAlt ? active.slice(0, lastNonEmpty + 1) : historyLines.concat(active.slice(0, lastNonEmpty + 1));
  screenEl.innerHTML = visible.join('\n') + '<span class="cursor"></span>';
  if (stick) screenEl.scrollTop = screenEl.scrollHeight;
}

async function sendSeq(data) {
  try {
    await fetch('/input?token=' + encodeURIComponent(TOKEN), {
      method: 'POST',
      headers: {'Content-Type': 'text/plain;charset=utf-8'},
      body: data
    });
  } catch (e) {}
}

function sendBox() {
  const el = document.getElementById('txt');
  const v = el.value;
  el.value = '';
  sendSeq(v + '\r');
}

document.getElementById('txt').addEventListener('keydown', e => {
  if (e.key === 'Enter') { e.preventDefault(); sendBox(); }
});

async function poll() {
  try {
    const r = await fetch('/poll?token=' + encodeURIComponent(TOKEN) + '&offset=' + offset);
    if (r.ok) {
      const j = await r.json();
      if (j.text && j.text.length > 0) {
        feedText(j.text);
        render();
      }
      offset = j.offset;
      if (j.oauth_url) {
        const bar = document.getElementById('oauth-bar');
        const link = document.getElementById('oauth-link');
        link.href = j.oauth_url;
        bar.style.display = 'flex';
      }
      if (j.exited) {
        useAlt = false;
        feedText('\r\n\r\n\x1b[32m[Sesión lista. Ya puedes pulsar "Listo" arriba para volver a Craft Anything.]\x1b[0m');
        render();
        return;
      }
    }
  } catch (e) {}
  setTimeout(poll, 110);
}
poll();
</script>
</body>
</html>
"###;

    fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = Vec::with_capacity(2048);
        let mut tmp = [0u8; 1024];
        let header_end;
        loop {
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if buf.len() > 32 * 1024 {
                return None;
            }
        }
        let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = head_str.lines();
        let first = lines.next()?;
        let mut parts = first.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();
        let mut content_len = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse::<usize>().unwrap_or(0).min(64 * 1024);
                }
            }
        }
        let mut body = buf[header_end..].to_vec();
        while body.len() < content_len {
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_len);
        Some((method, target, body))
    }

    fn write_http_response(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
        let hdr = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            status,
            ctype,
            body.len()
        );
        let _ = stream.write_all(hdr.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    pub fn run(args: &[String]) -> i32 {
        let Some((program, prog_args)) = args.split_first() else {
            eprintln!("Usage: ca-box pty-serve <program> [args...]");
            return 1;
        };

        let prefix = resolve_prefix();
        let files_dir = resolve_files_dir(&prefix);
        let work_dir = files_dir.join("projects");
        let _ = fs::create_dir_all(&work_dir);

        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let ws = libc::winsize {
            ws_row: 36,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &ws as *const libc::winsize as *mut libc::winsize,
            )
        };
        if rc != 0 || master_fd < 0 || slave_fd < 0 {
            eprintln!("openpty failed");
            return 1;
        }

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            eprintln!("fork failed");
            return 1;
        }

        if pid == 0 {
            unsafe {
                libc::close(master_fd);
                libc::setsid();
                #[allow(clippy::useless_conversion)]
                let _ = libc::ioctl(slave_fd, libc::TIOCSCTTY.into(), 0);
                libc::dup2(slave_fd, 0);
                libc::dup2(slave_fd, 1);
                libc::dup2(slave_fd, 2);
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }
            }
            let _ = std::env::set_current_dir(&work_dir);
            std::env::set_var("TERM", "xterm-256color");
            std::env::set_var("COLORTERM", "truecolor");
            std::env::set_var("HOME", &files_dir);
            std::env::set_var("PREFIX", &prefix);
            std::env::set_var("TMPDIR", prefix.join("tmp"));
            std::env::set_var("XDG_CONFIG_HOME", files_dir.join(".config"));
            std::env::set_var("XDG_DATA_HOME", files_dir.join(".local/share"));
            std::env::set_var("XDG_STATE_HOME", files_dir.join(".local/state"));
            std::env::set_var("XDG_CACHE_HOME", files_dir.join(".cache"));
            std::env::set_var("BROWSER", files_dir.join("runtime/bin/xdg-open"));
            let cert = prefix.join("etc/tls/cert.pem");
            if cert.is_file() {
                std::env::set_var("SSL_CERT_FILE", &cert);
                std::env::set_var("NODE_EXTRA_CA_CERTS", &cert);
                std::env::set_var("CURL_CA_BUNDLE", &cert);
            }
            std::env::set_var("TERMUX_VERSION", "0.118.1");
            std::env::set_var(
                "PATH",
                format!(
                    "{}:{}:{}:/system/bin",
                    prefix.join("bin").display(),
                    files_dir.join("runtime/bin").display(),
                    files_dir.join(".local/bin").display()
                ),
            );

            // Launch dedicated sign-in subcommands for OpenCode (`opencode auth login`) and
            // Codex (`codex login`) when invoked without explicit arguments so the user gets
            // the provider/OAuth sign-in flow immediately instead of an unconfigured blank TUI.
            let prog_basename = std::path::Path::new(program.as_str())
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(program.as_str());
            let effective: Vec<String> = if prog_args.is_empty() && prog_basename == "opencode" {
                vec![
                    "/system/bin/sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "\"{}\" auth list 2>/dev/null || true; echo ''; \"{}\" auth login",
                        program, program
                    ),
                ]
            } else if prog_args.is_empty() && prog_basename == "codex" {
                vec![
                    "/system/bin/sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "\"{}\" login status 2>&1 || true; echo ''; \"{}\" login",
                        program, program
                    ),
                ]
            } else {
                let mut v = Vec::with_capacity(prog_args.len() + 1);
                v.push(program.clone());
                v.extend(prog_args.iter().cloned());
                v
            };

            let Ok(c_prog) = CString::new(effective[0].as_str()) else {
                unsafe { libc::_exit(127) };
            };
            let mut c_args: Vec<CString> = Vec::with_capacity(effective.len());
            for a in &effective {
                if let Ok(ca) = CString::new(a.as_str()) {
                    c_args.push(ca);
                }
            }
            let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            unsafe {
                libc::execvp(c_prog.as_ptr(), ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        unsafe {
            libc::close(slave_fd);
        }

        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => {
                eprintln!("bind failed: {}", e);
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
                return 1;
            }
        };
        let _ = listener.set_nonblocking(true);
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let token = random_token();
        println!("CA_PTY_URL=http://127.0.0.1:{}/?token={}", port, token);
        let _ = std::io::stdout().flush();

        let shared = Arc::new(Mutex::new(SharedPty {
            buf: Vec::with_capacity(16384),
            base_offset: 0,
            oauth_url: None,
        }));
        let child_exited = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let master_writer_fd = unsafe { libc::dup(master_fd) };
        let master_writer = Arc::new(Mutex::new(unsafe { File::from_raw_fd(master_writer_fd) }));
        let child_pid = Arc::new(AtomicI32::new(pid));

        {
            let shared = Arc::clone(&shared);
            let child_exited = Arc::clone(&child_exited);
            let url_re = Regex::new(r"https://[A-Za-z0-9._~:/?#\[\]@!$&'()*+,;=%-]+").ok();
            thread::spawn(move || {
                let mut reader = unsafe { File::from_raw_fd(master_fd) };
                let mut chunk = [0u8; 4096];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => {
                            child_exited.store(true, Ordering::SeqCst);
                            break;
                        }
                        Ok(n) => {
                            if let Ok(mut st) = shared.lock() {
                                st.buf.extend_from_slice(&chunk[..n]);
                                if st.buf.len() > RING_CAP {
                                    let drop_n = st.buf.len() - (RING_CAP / 2);
                                    st.buf.drain(0..drop_n);
                                    st.base_offset += drop_n;
                                }
                                if let Some(re) = &url_re {
                                    let tail_start = st.buf.len().saturating_sub(4096);
                                    let tail =
                                        String::from_utf8_lossy(&st.buf[tail_start..]).into_owned();
                                    let mut found_url = None;
                                    for m in re.find_iter(&tail) {
                                        let u = m.as_str().trim_end_matches(|c: char| {
                                            matches!(
                                                c,
                                                ')' | ']' | '"' | '\'' | '.' | ',' | '\x1b'
                                            )
                                        });
                                        if u.contains("auth")
                                            || u.contains("login")
                                            || u.contains("oauth")
                                            || u.contains("device")
                                            || u.contains("google.com")
                                            || u.contains("claude.ai")
                                            || u.contains("anthropic.com")
                                            || u.contains("openai.com")
                                            || u.contains("chatgpt.com")
                                            || u.contains("qwen.ai")
                                            || u.contains("github.com")
                                            || u.contains("opencode.ai")
                                            || u.contains("openrouter.ai")
                                        {
                                            found_url = Some(u.to_string());
                                        }
                                    }
                                    if let Some(u) = found_url {
                                        st.oauth_url = Some(u);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }

        let mut last_activity = Instant::now();
        while !stop_flag.load(Ordering::Relaxed) {
            if last_activity.elapsed() > Duration::from_secs(1800) {
                break;
            }
            let mut status: libc::c_int = 0;
            let w = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if w == pid {
                child_exited.store(true, Ordering::SeqCst);
            }

            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    last_activity = Instant::now();
                    let Some((method, target, body)) = read_http_request(&mut stream) else {
                        continue;
                    };
                    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                    let req_tok = query_param(query, "token").unwrap_or_default();
                    if req_tok != token {
                        write_http_response(&mut stream, "403 Forbidden", "text/plain", b"forbidden");
                        continue;
                    }
                    match (method.as_str(), path) {
                        ("GET", "/") => {
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "text/html; charset=utf-8",
                                HTML_PAGE.as_bytes(),
                            );
                        }
                        ("GET", "/poll") => {
                            let req_off = query_param(query, "offset")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(0);
                            let payload = if let Ok(st) = shared.lock() {
                                let eff = req_off.max(st.base_offset);
                                let rel = eff.saturating_sub(st.base_offset).min(st.buf.len());
                                let slice = &st.buf[rel..];
                                let next_off = st.base_offset + st.buf.len();
                                json!({
                                    "offset": next_off,
                                    "text": String::from_utf8_lossy(slice),
                                    "exited": child_exited.load(Ordering::SeqCst),
                                    "oauth_url": st.oauth_url,
                                })
                            } else {
                                json!({"offset": req_off, "text": "", "exited": false})
                            };
                            let bytes = payload.to_string().into_bytes();
                            write_http_response(&mut stream, "200 OK", "application/json", &bytes);
                        }
                        ("POST", "/input") => {
                            if let Ok(mut w) = master_writer.lock() {
                                let _ = w.write_all(&body);
                                let _ = w.flush();
                            }
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                b"{\"ok\":true}",
                            );
                        }
                        ("POST", "/close") => {
                            stop_flag.store(true, Ordering::SeqCst);
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                b"{\"ok\":true}",
                            );
                        }
                        _ => {
                            write_http_response(
                                &mut stream,
                                "404 Not Found",
                                "text/plain",
                                b"not found",
                            );
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }

        let p = child_pid.load(Ordering::Relaxed);
        if p > 0 && !child_exited.load(Ordering::SeqCst) {
            unsafe {
                libc::kill(p, libc::SIGTERM);
            }
        }
        0
    }
}

pub fn run(args: &[String]) -> i32 {
    #[cfg(unix)]
    {
        unix_pty::run(args)
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        eprintln!("pty-serve is only supported on Unix/Android");
        1
    }
}
