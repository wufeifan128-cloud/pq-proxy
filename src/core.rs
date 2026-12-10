//! sing-box 配置生成、进程启停、系统代理设置、PAC 生成。

use crate::sub::{Node, Protocol};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

pub const LISTEN_PORT: u16 = 10809;

fn vless_outbound(node: &Node) -> Value {
    let mut ob = json!({
        "type": "vless",
        "tag": "proxy",
        "server": node.host,
        "server_port": node.port,
        "uuid": node.uuid,
    });
    let security = node.param("security").unwrap_or("none");
    let flow = node.param("flow").unwrap_or("");
    if !flow.is_empty() {
        ob["flow"] = json!(flow);
    }
    let net = node.param("type").unwrap_or("tcp");
    // TLS / Reality
    match security {
        "tls" | "reality" => {
            let sni = node.param("sni").unwrap_or(&node.host).to_string();
            let fp = node.param("fp").unwrap_or("chrome").to_string();
            let mut tls = json!({
                "enabled": true,
                "server_name": sni,
                "utls": {"enabled": true, "fingerprint": fp},
            });
            if security == "reality" {
                tls["reality"] = json!({
                    "enabled": true,
                    "public_key": node.param("pbk").unwrap_or(""),
                    "short_id": node.param("sid").unwrap_or(""),
                });
            }
            ob["tls"] = tls;
        }
        _ => {}
    }
    // Transport
    match net {
        "ws" => {
            let path = node.param("path").unwrap_or("/");
            let host_hdr = node.param("host").unwrap_or("");
            let mut transport = json!({
                "type": "ws",
                "path": path,
            });
            if !host_hdr.is_empty() {
                transport["headers"] = json!({"Host": host_hdr});
            }
            ob["transport"] = transport;
        }
        "grpc" => {
            ob["transport"] = json!({
                "type": "grpc",
                "service_name": node.param("serviceName").unwrap_or(""),
            });
        }
        _ => {}
    }
    ob
}

fn hysteria2_outbound(node: &Node) -> Value {
    let sni = node.param("sni").unwrap_or(&node.host).to_string();
    let insecure_raw = node.param("insecure").unwrap_or("0");
    let insecure = insecure_raw == "1" || insecure_raw.eq_ignore_ascii_case("true");
    let mut ob = json!({
        "type": "hysteria2",
        "tag": "proxy",
        "server": node.host,
        "server_port": node.port,
        "password": node.password,
        "tls": {
            "enabled": true,
            "server_name": sni,
            "insecure": insecure,
        },
    });
    // obfs 只有 salamander 类型且带密码时才写；pinSHA256 sing-box 不支持，直接忽略
    if node.param("obfs").unwrap_or("") == "salamander" {
        if let Some(obfs_pw) = node.param("obfs-password") {
            ob["obfs"] = json!({"type": "salamander", "password": obfs_pw});
        }
    }
    ob
}

/// 生成 sing-box 配置 JSON 并写入文件。
pub fn generate_config(node: &Node, path: &Path) -> io::Result<()> {
    let outbound = match node.protocol {
        Protocol::Vless => vless_outbound(node),
        Protocol::Hysteria2 => hysteria2_outbound(node),
    };
    let config = json!({
        "log": {"level": "info"},
        "inbounds": [
            {"type": "mixed", "tag": "mixed-in", "listen": "127.0.0.1", "listen_port": LISTEN_PORT}
        ],
        "outbounds": [
            outbound,
            {"type": "direct", "tag": "direct"},
            {"type": "block", "tag": "block"}
        ],
        "route": {"final": "proxy"}
    });
    fs::write(
        path,
        serde_json::to_string_pretty(&config)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?,
    )
}

/// 启动 sing-box（无窗口）。
pub fn start_singbox(exe_dir: &Path, config_path: &Path) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    let exe = exe_dir.join("sing-box.exe");
    Command::new(exe)
        .args(["run", "-c"])
        .arg(config_path)
        .args(["-D"])
        .arg(exe_dir)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn()
}

pub fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

// ---------- 系统代理 ----------

const IE_SETTINGS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

fn ie_key() -> io::Result<winreg::RegKey> {
    use winreg::enums::*;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(IE_SETTINGS, KEY_WRITE)
}

fn refresh_internet_settings() {
    use winapi::shared::minwindef::LPVOID;
    use winapi::um::wininet::{
        InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
    };
    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut::<std::ffi::c_void>() as LPVOID,
            0,
        );
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut::<std::ffi::c_void>() as LPVOID,
            0,
        );
    }
}

/// 全局模式：系统代理设为 127.0.0.1:10809，清除 PAC。
pub fn set_global_proxy() -> io::Result<()> {
    let key = ie_key()?;
    key.set_value("ProxyEnable", &1u32)?;
    key.set_value("ProxyServer", &format!("127.0.0.1:{}", LISTEN_PORT))?;
    let _ = key.delete_value("AutoConfigURL");
    refresh_internet_settings();
    Ok(())
}

/// 规则模式：系统代理设为 PAC 文件（代理地址作为后备也写入）。
pub fn set_pac_proxy(pac_path: &Path) -> io::Result<()> {
    let url = format!(
        "file:///{}",
        pac_path.to_string_lossy().replace('\\', "/")
    );
    let key = ie_key()?;
    key.set_value("ProxyEnable", &1u32)?;
    key.set_value("ProxyServer", &format!("127.0.0.1:{}", LISTEN_PORT))?;
    key.set_value("AutoConfigURL", &url)?;
    refresh_internet_settings();
    Ok(())
}

/// 恢复：关闭系统代理，清空 PAC。
pub fn restore_proxy() -> io::Result<()> {
    let key = ie_key()?;
    key.set_value("ProxyEnable", &0u32)?;
    let _ = key.delete_value("AutoConfigURL");
    let _ = key.delete_value("ProxyServer");
    refresh_internet_settings();
    Ok(())
}

// ---------- PAC ----------

pub const PROXY_DOMAINS: &[&str] = &[
    "google.com",
    "googleapis.com",
    "gstatic.com",
    "googlevideo.com",
    "youtube.com",
    "youtu.be",
    "ytimg.com",
    "ggpht.com",
    "facebook.com",
    "fbcdn.net",
    "instagram.com",
    "cdninstagram.com",
    "twitter.com",
    "x.com",
    "twimg.com",
    "github.com",
    "githubusercontent.com",
    "gitlab.com",
    "wikipedia.org",
    "wikimedia.org",
    "openai.com",
    "chatgpt.com",
    "oaistatic.com",
    "claude.ai",
    "anthropic.com",
    "telegram.org",
    "discord.com",
    "discordapp.com",
    "netflix.com",
    "twitch.tv",
    "reddit.com",
    "stackoverflow.com",
    "stackexchange.com",
    "medium.com",
    "dropbox.com",
    "zoom.us",
    "slack.com",
    "whatsapp.com",
    "vimeo.com",
    "spotify.com",
    "tiktok.com",
    "pinterest.com",
    "quora.com",
    "arxiv.org",
    "bbc.com",
    "cnn.com",
    "nytimes.com",
    "theguardian.com",
    "yahoo.com",
    "duckduckgo.com",
    "bing.com",
    "msn.com",
    "live.com",
    "gmail.com",
    "drive.google.com",
    "docs.google.com",
    "maps.google.com",
    "play.google.com",
    "android.com",
    "cloudflare.com",
    "docker.com",
    "npmjs.com",
    "pypi.org",
    "python.org",
    "crates.io",
    "rust-lang.org",
    "apple.com",
    "microsoft.com",
    "outlook.com",
    "onedrive.live.com",
];

pub fn generate_pac(path: &Path) -> io::Result<()> {
    let mut domains = String::new();
    for d in PROXY_DOMAINS {
        domains.push_str(&format!("\"{}\",", d));
    }
    let pac = format!(
        "function FindProxyForURL(url, host) {{\n  var proxy = \"PROXY 127.0.0.1:{port}\";\n  var domains = [{domains}];\n  for (var i = 0; i < domains.length; i++) {{\n    if (host === domains[i] || host.endsWith(\".\" + domains[i])) return proxy;\n  }}\n  return \"DIRECT\";\n}}\n",
        port = LISTEN_PORT,
        domains = domains
    );
    fs::write(path, pac)
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}
