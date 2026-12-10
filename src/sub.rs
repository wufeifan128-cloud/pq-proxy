//! 订阅解析：base64 解码、节点 URI 解析、地区提取与分组。

use base64::Engine;
use percent_encoding::percent_decode_str;
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Protocol {
    Vless,
    Hysteria2,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub region: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub uuid: String,
    pub password: String,
    pub params: Vec<(String, String)>,
    pub raw: String,
}

impl Node {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

fn decode_percent(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => out.push((decode_percent(k), decode_percent(v))),
            None => out.push((decode_percent(pair), String::new())),
        }
    }
    out
}

/// 地区关键词：中文子串优先，代码按 token 匹配。
fn detect_region(name: &str) -> String {
    let lower = name.to_lowercase();
    // 中文关键词
    let cn: &[(&str, &str)] = &[
        ("新加坡", "新加坡"),
        ("日本", "日本"),
        ("美国", "美国"),
        ("香港", "中国香港"),
        ("台湾", "台湾"),
        ("韩国", "韩国"),
        ("英国", "英国"),
        ("德国", "德国"),
        ("加拿大", "加拿大"),
        ("法国", "法国"),
        ("澳大利亚", "澳大利亚"),
        ("印度", "印度"),
        ("俄罗斯", "俄罗斯"),
        ("土耳其", "土耳其"),
        ("荷兰", "荷兰"),
        ("瑞士", "瑞士"),
        ("瑞典", "瑞典"),
        ("挪威", "挪威"),
        ("芬兰", "芬兰"),
        ("意大利", "意大利"),
        ("西班牙", "西班牙"),
        ("巴西", "巴西"),
        ("墨西哥", "墨西哥"),
        ("阿根廷", "阿根廷"),
        ("南非", "南非"),
        ("埃及", "埃及"),
        ("泰国", "泰国"),
        ("越南", "越南"),
        ("马来西亚", "马来西亚"),
        ("印尼", "印度尼西亚"),
        ("菲律宾", "菲律宾"),
    ];
    for (kw, region) in cn {
        if lower.contains(kw) {
            return region.to_string();
        }
    }
    // 英文/代码 token 匹配：按非字母数字切分，token 等于代码，
    // 或 token 是代码 + 数字（如 sg1、us01）
    let tokens: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect();
    let codes: &[(&str, &str)] = &[
        ("sg", "新加坡"),
        ("singapore", "新加坡"),
        ("jp", "日本"),
        ("japan", "日本"),
        ("us", "美国"),
        ("usa", "美国"),
        ("america", "美国"),
        ("hk", "中国香港"),
        ("hongkong", "中国香港"),
        ("tw", "台湾"),
        ("taiwan", "台湾"),
        ("kr", "韩国"),
        ("korea", "韩国"),
        ("uk", "英国"),
        ("london", "英国"),
        ("de", "德国"),
        ("germany", "德国"),
        ("ca", "加拿大"),
        ("canada", "加拿大"),
        ("fr", "法国"),
        ("france", "法国"),
        ("au", "澳大利亚"),
        ("australia", "澳大利亚"),
        ("in", "印度"),
        ("india", "印度"),
        ("nl", "荷兰"),
        ("tr", "土耳其"),
        ("br", "巴西"),
    ];
    for tok in &tokens {
        for (code, region) in codes {
            if tok == code
                || (tok.len() > code.len()
                    && tok.starts_with(code)
                    && tok[code.len()..].chars().all(|c| c.is_ascii_digit()))
            {
                return region.to_string();
            }
        }
    }
    "其他".to_string()
}

fn parse_node_uri(line: &str) -> Option<Node> {
    let url = Url::parse(line).ok()?;
    let protocol = match url.scheme() {
        "vless" => Protocol::Vless,
        "hysteria2" => Protocol::Hysteria2,
        _ => return None,
    };
    let host = url.host_str()?.to_string();
    let port = url.port().unwrap_or(443);
    let name = match url.fragment() {
        Some(f) if !f.is_empty() => decode_percent(f),
        _ => format!("{}:{}", host, port),
    };
    let params = parse_query(url.query().unwrap_or(""));
    let (uuid, password) = match protocol {
        Protocol::Vless => (decode_percent(url.username()), String::new()),
        Protocol::Hysteria2 => (String::new(), decode_percent(url.username())),
    };
    let region = detect_region(&name);
    Some(Node {
        name,
        region,
        protocol,
        host,
        port,
        uuid,
        password,
        params,
        raw: line.to_string(),
    })
}

fn decode_whole_base64(text: &str) -> Option<Vec<String>> {
    let mut b64: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    while b64.len() % 4 != 0 {
        b64.push('=');
    }
    let decoded =
        base64::engine::general_purpose::STANDARD.decode(&b64).ok()?;
    let s = String::from_utf8(decoded).ok()?;
    let lines: Vec<String> = s
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

/// 解析订阅文本：支持整个文件是 base64 串，或明文节点 URI 列表。
pub fn parse_subscription(text: &str) -> Vec<Node> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String>;
    if !trimmed.contains("://") {
        // 可能是整段 base64
        lines = decode_whole_base64(trimmed).unwrap_or_else(|| {
            trimmed
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        });
    } else {
        lines = trimmed
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
    }
    // 每一行也可能单独是 base64 编码的节点 URI
    let mut nodes = Vec::new();
    for line in lines.drain(..) {
        if let Some(n) = parse_node_uri(&line) {
            nodes.push(n);
            continue;
        }
        if let Some(decoded_lines) = decode_whole_base64(&line) {
            for dl in decoded_lines {
                if let Some(n) = parse_node_uri(&dl) {
                    nodes.push(n);
                }
            }
        }
    }
    nodes
}

#[derive(Clone, Debug)]
pub struct RegionInfo {
    pub name: String,
    pub node_indices: Vec<usize>,
    pub best_ms: Option<u128>,
}

/// 按地区分组，返回地区列表（未排序）。
pub fn group_by_region(nodes: &[Node]) -> Vec<RegionInfo> {
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if !map.contains_key(&n.region) {
            order.push(n.region.clone());
        }
        map.entry(n.region.clone()).or_default().push(i);
    }
    order
        .into_iter()
        .map(|name| RegionInfo {
            node_indices: map.remove(&name).unwrap_or_default(),
            name,
            best_ms: None,
        })
        .collect()
}
