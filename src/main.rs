#![windows_subsystem = "windows"]

//! pq-proxy：代理切换器 GUI。
//! 加载订阅 → 按地区测速 → 自动选最低延迟地区 → 规则/全局切换 → 启动 sing-box 代理。

mod core;
mod latency;
mod sub;

use crate::core as proxycore;
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;
use sub::{group_by_region, parse_subscription, Node, RegionInfo};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Rule,
    Global,
}

struct App {
    nodes: Vec<Node>,
    regions: Vec<RegionInfo>,
    latencies: Vec<Option<u128>>,
    selected_region: Option<usize>,
    testing: bool,
    test_rx: Option<Receiver<Vec<Option<u128>>>>,
    mode: Mode,
    running: bool,
    child: Option<std::process::Child>,
    logs: Vec<String>,
    sub_path: String,
    sub_url: String,
    status: String,
}

impl Default for App {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            regions: Vec::new(),
            latencies: Vec::new(),
            selected_region: None,
            testing: false,
            test_rx: None,
            mode: Mode::Rule,
            running: false,
            child: None,
            logs: Vec::new(),
            sub_path: String::new(),
            sub_url: String::new(),
            status: "就绪".to_string(),
        }
    }
}

impl App {
    fn log(&mut self, msg: impl Into<String>) {
        self.logs.push(msg.into());
        if self.logs.len() > 300 {
            let excess = self.logs.len() - 300;
            self.logs.drain(..excess);
        }
    }

    fn exe_dir() -> PathBuf {
        proxycore::exe_dir()
    }

    fn load_from_text(&mut self, text: &str) {
        let nodes = parse_subscription(text);
        self.nodes = nodes;
        self.latencies = vec![None; self.nodes.len()];
        self.regions = group_by_region(&self.nodes);
        self.selected_region = None;
        self.log(format!("已加载 {} 个节点", self.nodes.len()));
        if !self.nodes.is_empty() {
            self.start_test();
        }
    }

    fn load_from_file(&mut self, path: &PathBuf) {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.sub_path = path.to_string_lossy().into_owned();
                self.load_from_text(&text);
            }
            Err(e) => self.log(format!("读取订阅文件失败：{}", e)),
        }
    }

    fn load_default(&mut self) {
        let path = Self::exe_dir().join("subscription.txt");
        if path.exists() {
            self.load_from_file(&path);
        } else {
            self.log("未找到同目录下的 subscription.txt，请选择订阅文件或粘贴订阅链接");
        }
    }

    fn start_test(&mut self) {
        if self.nodes.is_empty() || self.testing {
            return;
        }
        self.testing = true;
        self.status = "测速中…".to_string();
        let nodes = self.nodes.clone();
        let (tx, rx) = channel();
        self.test_rx = Some(rx);
        std::thread::spawn(move || {
            let results = latency::test_all(&nodes, Duration::from_secs(3));
            let _ = tx.send(results);
        });
        self.log("开始测速…");
    }

    fn finish_test(&mut self, results: Vec<Option<u128>>) {
        self.testing = false;
        self.latencies = results;
        for region in &mut self.regions {
            region.best_ms = region
                .node_indices
                .iter()
                .filter_map(|&i| self.latencies.get(i).copied().flatten())
                .min();
        }
        self.regions.sort_by(|a, b| match (a.best_ms, b.best_ms) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.name.cmp(&b.name),
        });
        self.selected_region = self.regions.iter().position(|r| r.best_ms.is_some());
        self.status = "测速完成".to_string();
        if let Some(i) = self.selected_region {
            self.log(format!(
                "测速完成，最低延迟地区：{}（{}ms）",
                self.regions[i].name,
                self.regions[i].best_ms.unwrap_or(0)
            ));
        } else {
            self.log("测速完成，没有节点测到延迟");
        }
    }

    /// 返回所选地区里延迟最低的节点（及其延迟）；都测不到时返回该地区第一个节点。
    fn selected_node(&self) -> Option<(Node, Option<u128>)> {
        let ri = self.selected_region?;
        let region = self.regions.get(ri)?;
        let mut best: Option<(u128, usize)> = None;
        for &i in &region.node_indices {
            if let Some(Some(ms)) = self.latencies.get(i) {
                if best.map_or(true, |(b, _)| *ms < b) {
                    best = Some((*ms, i));
                }
            }
        }
        match best {
            Some((ms, i)) => self.nodes.get(i).map(|n| (n.clone(), Some(ms))),
            None => region
                .node_indices
                .first()
                .and_then(|&i| self.nodes.get(i))
                .map(|n| (n.clone(), None)),
        }
    }

    fn start_proxy(&mut self) {
        if self.running {
            return;
        }
        let Some((node, node_ms)) = self.selected_node() else {
            self.log("请先选择地区并测速");
            return;
        };
        let dir = Self::exe_dir();
        if !dir.join("sing-box.exe").exists() {
            self.log("找不到 sing-box.exe，请把它放到 exe 同目录");
            return;
        }
        let config_path = dir.join("sing-box.json");
        if let Err(e) = proxycore::generate_config(&node, &config_path) {
            self.log(format!("生成 sing-box 配置失败：{}", e));
            return;
        }
        match proxycore::start_singbox(&dir, &config_path) {
            Ok(child) => {
                self.child = Some(child);
                let res = match self.mode {
                    Mode::Global => proxycore::set_global_proxy(),
                    Mode::Rule => {
                        let pac = dir.join("pq-proxy.pac");
                        match proxycore::generate_pac(&pac) {
                            Ok(()) => proxycore::set_pac_proxy(&pac),
                            Err(e) => Err(e),
                        }
                    }
                };
                match res {
                    Ok(()) => {
                        self.running = true;
                        self.status = "运行中".to_string();
                        let ms_text = match node_ms {
                            Some(ms) => format!("{}ms", ms),
                            None => "未测到".to_string(),
                        };
                        let mode_text = if self.mode == Mode::Global {
                            "全局"
                        } else {
                            "规则"
                        };
                        self.log(format!(
                            "已启动：{} / {}（{}），模式：{}",
                            node.region, node.name, ms_text, mode_text
                        ));
                    }
                    Err(e) => {
                        self.log(format!("设置系统代理失败：{}", e));
                        if let Some(mut c) = self.child.take() {
                            proxycore::stop_child(&mut c);
                        }
                    }
                }
            }
            Err(e) => self.log(format!("启动 sing-box 失败：{}", e)),
        }
    }

    fn stop_proxy(&mut self) {
        if let Some(mut c) = self.child.take() {
            proxycore::stop_child(&mut c);
        }
        if let Err(e) = proxycore::restore_proxy() {
            self.log(format!("恢复系统代理失败：{}", e));
        }
        self.running = false;
        self.status = "已停止".to_string();
        self.log("已停止代理，系统代理已恢复");
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            proxycore::stop_child(&mut c);
        }
        let _ = proxycore::restore_proxy();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 接收测速结果
        if self.testing {
            if let Some(rx) = &self.test_rx {
                if let Ok(results) = rx.try_recv() {
                    self.finish_test(results);
                    self.test_rx = None;
                }
            }
            ctx.request_repaint();
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("pq-proxy");
                ui.label(format!("状态：{}", self.status));
            });
        });

        egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| {
            ui.label("日志：");
            egui::ScrollArea::vertical()
                .max_height(140.0)
                .show(ui, |ui| {
                    for line in &self.logs {
                        ui.monospace(line);
                    }
                });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("订阅文件：");
                ui.label(self.sub_path.clone());
                if ui.button("打开订阅文件").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("订阅文件", &["txt"])
                        .pick_file()
                    {
                        self.load_from_file(&path);
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("订阅链接：");
                ui.text_edit_singleline(&mut self.sub_url);
                if ui.button("下载并加载").clicked() {
                    let url = self.sub_url.trim().to_string();
                    if !url.is_empty() {
                        match download_url(&url) {
                            Ok(text) => {
                                self.log("订阅链接下载成功");
                                self.load_from_text(&text);
                            }
                            Err(e) => self.log(format!("下载订阅失败：{}", e)),
                        }
                    }
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("模式：");
                ui.radio_value(&mut self.mode, Mode::Rule, "规则");
                ui.radio_value(&mut self.mode, Mode::Global, "全局");
                if ui.button("测速").clicked() {
                    self.start_test();
                }
                if self.running {
                    if ui.button("停止").clicked() {
                        self.stop_proxy();
                    }
                } else if ui.button("启动").clicked() {
                    self.start_proxy();
                }
                if self.testing {
                    ui.spinner();
                    ui.label("测速中…");
                }
            });
            ui.separator();
            ui.label("地区（按最低延迟排序）：");
            egui::ScrollArea::vertical().show(ui, |ui| {
                for idx in 0..self.regions.len() {
                    let region = &self.regions[idx];
                    let best = match region.best_ms {
                        Some(ms) => format!("{}ms", ms),
                        None => "未测到".to_string(),
                    };
                    let text = format!(
                        "{}（{} 个节点）  最低延迟：{}",
                        region.name,
                        region.node_indices.len(),
                        best
                    );
                    let selected = self.selected_region == Some(idx);
                    if ui.selectable_label(selected, text).clicked() {
                        self.selected_region = Some(idx);
                    }
                }
                if self.regions.is_empty() {
                    ui.label("暂无节点，请先加载订阅");
                }
            });
        });
    }
}

fn download_url(url: &str) -> std::io::Result<String> {
    let out = std::process::Command::new("curl")
        .args(["-sL", "--max-time", "30", url])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            "curl 下载失败",
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 加载系统中文字体，否则界面中文会显示为空白。
fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyhbd.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
        "C:\\Windows\\Fonts\\Deng.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes));
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.insert(0, "cjk".to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                family.insert(0, "cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([560.0, 720.0])
            .with_title("pq-proxy"),
        ..Default::default()
    };
    eframe::run_native(
        "pq-proxy",
        options,
        Box::new(|cc| {
            setup_fonts(&cc.egui_ctx);
            let mut app = App::default();
            app.load_default();
            Ok(Box::new(app))
        }),
    )
}
