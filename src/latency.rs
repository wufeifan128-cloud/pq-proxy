//! 并发 TCP 测速：每个节点测 2 次取最小值，超时 3 秒。

use crate::sub::Node;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

fn test_one(node: &Node, timeout: Duration) -> Option<u128> {
    let addr = (node.host.as_str(), node.port)
        .to_socket_addrs()
        .ok()?
        .next()?;
    let mut best: Option<u128> = None;
    for _ in 0..2 {
        let start = Instant::now();
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            let ms = start.elapsed().as_millis();
            best = Some(match best {
                Some(b) => b.min(ms),
                None => ms,
            });
        }
    }
    best
}

/// 对所有节点并发测速，返回与 nodes 一一对应的延迟（毫秒），测不到为 None。
/// hysteria2 节点是 UDP 协议，TCP 连不上时返回 None，不报错。
pub fn test_all(nodes: &[Node], timeout: Duration) -> Vec<Option<u128>> {
    let mut handles = Vec::with_capacity(nodes.len());
    for node in nodes {
        let node = node.clone();
        handles.push(std::thread::spawn(move || test_one(&node, timeout)));
    }
    handles
        .into_iter()
        .map(|h| h.join().unwrap_or(None))
        .collect()
}
