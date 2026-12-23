//! egui 介面：類似 FortiClient 的單視窗版面（上方分頁列 + 中央內容 + 下方狀態列）。

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui;

use crate::config::{
    AppConfig, BackendKind, ProcessAction, ProcessMatch, Rule, RuleKind, VpnProfile,
};
use crate::credentials;
use crate::listener::ftp::FTP_PORT;
use crate::platform::tray::Tray;
use crate::platform::{privilege, rdp, ssh, web, winrm};
use crate::runtime::{BackendHandle, UiCommand};
use crate::state::{format_mb, ConnStatus, ListenerStatus, LogLevel, Shared, SharedHandle};
use crate::vpn_manager::ConnectRequest;

const CJK_FONT: &str = "noto_sans_tc";

const COLOR_OK: egui::Color32 = egui::Color32::from_rgb(46, 160, 67);
const COLOR_BUSY: egui::Color32 = egui::Color32::from_rgb(210, 153, 34);
const COLOR_ERROR: egui::Color32 = egui::Color32::from_rgb(218, 54, 51);
const COLOR_IDLE: egui::Color32 = egui::Color32::from_rgb(130, 130, 130);

// ---------------------------------------------------------------------------
// 字型
// ---------------------------------------------------------------------------

/// 中文字型的來源，顯示在 Log 供排查豆腐字（□□□）問題。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontSource {
    /// 內嵌於執行檔的 Noto Sans TC（Static）。沒有放字型檔的建置不會用到這個值。
    #[cfg_attr(not(embedded_font), allow(dead_code))]
    Embedded,
    /// 建置時沒有放字型檔，改用系統字型（值為字型檔路徑）。
    #[cfg_attr(embedded_font, allow(dead_code))]
    System(String),
    /// 找不到任何中文字型。
    Missing,
}

/// 載入繁體中文字型，並設為 Proportional 與 Monospace 兩個字族的 Fallback，
/// 讓標籤、表格與 Log 視窗內的中文都能正常顯示。
pub fn setup_custom_fonts(ctx: &egui::Context) -> FontSource {
    let Some((data, source)) = load_cjk_font() else {
        return FontSource::Missing;
    };
    let mut fonts: egui::FontDefinitions = egui::FontDefinitions::default();
    fonts.font_data.insert(CJK_FONT.to_owned(), Arc::new(data));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        // 放在清單最後 = Fallback：英數符號沿用 egui 內建字型，缺字（中文）才落到 Noto Sans TC。
        fonts
            .families
            .entry(family)
            .or_default()
            .push(CJK_FONT.to_owned());
    }
    ctx.set_fonts(fonts);
    source
}

/// 有放字型檔時（`build.rs` 設定 `cfg(embedded_font)`），直接內嵌進執行檔。
#[cfg(embedded_font)]
fn load_cjk_font() -> Option<(egui::FontData, FontSource)> {
    let bytes: &'static [u8] = include_bytes!("../assets/fonts/NotoSansTC-Regular.ttf");
    Some((egui::FontData::from_static(bytes), FontSource::Embedded))
}

/// 沒放字型檔時的備援：依序嘗試各平台常見的系統中文字型。
#[cfg(not(embedded_font))]
fn load_cjk_font() -> Option<(egui::FontData, FontSource)> {
    const CANDIDATES: [&str; 7] = [
        "C:\\Windows\\Fonts\\msjh.ttc",
        "C:\\Windows\\Fonts\\msjh.ttf",
        "C:\\Windows\\Fonts\\mingliu.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    CANDIDATES.iter().find_map(|path| {
        let bytes: Vec<u8> = std::fs::read(path).ok()?;
        Some((
            egui::FontData::from_owned(bytes),
            FontSource::System((*path).to_owned()),
        ))
    })
}

// ---------------------------------------------------------------------------
// App 狀態
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Connect,
    Rules,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftKind {
    PortForward,
    Socks5Proxy,
    ProcessRule,
}

impl DraftKind {
    fn label(self) -> &'static str {
        match self {
            Self::PortForward => "port_forward（Port 轉發）",
            Self::Socks5Proxy => "socks5_proxy（SOCKS5 Proxy）",
            Self::ProcessRule => "process_rule（應用程式分流，預留）",
        }
    }
}

/// 新增／編輯規則時的表單內容。
struct RuleDraft {
    /// `None` 代表新增。
    id: Option<u64>,
    name: String,
    enabled: bool,
    kind: DraftKind,
    listen_host: String,
    listen_port: u16,
    target_host: String,
    target_port: u16,
    login_user: String,
    process_name: String,
}

impl RuleDraft {
    fn new() -> Self {
        Self {
            id: None,
            name: String::new(),
            enabled: true,
            kind: DraftKind::PortForward,
            listen_host: "127.0.0.1".to_owned(),
            listen_port: 13389,
            target_host: String::new(),
            target_port: 3389,
            login_user: String::new(),
            process_name: String::new(),
        }
    }

    fn from_rule(rule: &Rule) -> Self {
        let mut draft: RuleDraft = Self::new();
        draft.id = Some(rule.id);
        draft.name = rule.name.clone();
        draft.enabled = rule.enabled;
        match &rule.kind {
            RuleKind::PortForward {
                listen_host,
                listen_port,
                target_host,
                target_port,
                login_user,
            } => {
                draft.kind = DraftKind::PortForward;
                draft.login_user = login_user.clone();
                draft.listen_host = listen_host.clone();
                draft.listen_port = *listen_port;
                draft.target_host = target_host.clone();
                draft.target_port = *target_port;
            }
            RuleKind::Socks5Proxy {
                listen_host,
                listen_port,
            } => {
                draft.kind = DraftKind::Socks5Proxy;
                draft.listen_host = listen_host.clone();
                draft.listen_port = *listen_port;
            }
            RuleKind::ProcessRule { matcher, .. } => {
                draft.kind = DraftKind::ProcessRule;
                draft.process_name = match matcher {
                    ProcessMatch::ExeName(value) | ProcessMatch::ExePath(value) => value.clone(),
                };
            }
        }
        draft
    }

    /// 驗證並轉成規則內容。
    fn build(&self) -> Result<RuleKind, String> {
        if self.name.trim().is_empty() {
            return Err("請填寫規則名稱".to_owned());
        }
        let listen_host: String = self.listen_host.trim().to_owned();
        match self.kind {
            DraftKind::PortForward => {
                let target_host: String = self.target_host.trim().to_owned();
                if listen_host.is_empty() || target_host.is_empty() {
                    return Err("請填寫監聽位址與目標主機".to_owned());
                }
                // 登入帳號只對 SSH 與 WinRM 有意義；改成其他埠就清掉。
                let login_user: String = if uses_login_user(self.target_port) {
                    self.login_user.trim().to_owned()
                } else {
                    String::new()
                };
                ssh::validate_user(&login_user)?;
                Ok(RuleKind::PortForward {
                    listen_host,
                    listen_port: self.listen_port,
                    target_host,
                    target_port: self.target_port,
                    login_user,
                })
            }
            DraftKind::Socks5Proxy => {
                if listen_host.is_empty() {
                    return Err("請填寫監聽位址".to_owned());
                }
                Ok(RuleKind::Socks5Proxy {
                    listen_host,
                    listen_port: self.listen_port,
                })
            }
            DraftKind::ProcessRule => {
                let name: String = self.process_name.trim().to_owned();
                if name.is_empty() {
                    return Err("請填寫執行檔名稱".to_owned());
                }
                Ok(RuleKind::ProcessRule {
                    matcher: ProcessMatch::ExeName(name),
                    action: ProcessAction::ViaVpn,
                })
            }
        }
    }
}

/// 目標埠是否屬於會用到「登入帳號」的服務（SSH、WinRM）。
fn uses_login_user(target_port: u16) -> bool {
    target_port == ssh::SSH_PORT || winrm::tls_for(target_port).is_some()
}

/// 規則表格內的按鈕動作（在表格畫完之後才處理，避免邊走訪邊修改）。
enum RuleAction {
    Toggled,
    LaunchRdp(String, u16),
    LaunchSsh(String, u16, String),
    OpenWeb(&'static str, String, u16),
    /// 主機、埠、帳號、是否使用 TLS。
    LaunchWinrm(String, u16, String, bool),
    Edit(usize),
    Delete(usize),
}

pub struct VpnApp {
    shared: SharedHandle,
    backend: BackendHandle,
    config: AppConfig,
    /// 只存在記憶體；勾選「記住密碼」時另存到系統憑證庫，絕不寫入 config.json。
    password: String,
    /// 暫時以明文顯示密碼欄，方便檢查有沒有打錯（不會儲存）。
    show_password: bool,
    tab: Tab,
    elevated: bool,
    draft: Option<RuleDraft>,
    /// 規則頁籤的提示／錯誤訊息。
    notice: Option<String>,
    /// 系統匣圖示（僅 Windows；建立失敗或其他平台為 `None`）。
    tray: Option<Tray>,
}

impl VpnApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> std::io::Result<Self> {
        let font_source: FontSource = setup_custom_fonts(&cc.egui_ctx);
        let shared: SharedHandle = Shared::new(cc.egui_ctx.clone());

        let (config, config_warning) = AppConfig::load();
        if let Some(warning) = config_warning {
            shared.warn(warning);
        }
        match &font_source {
            FontSource::Embedded => shared.info("字型：內嵌 Noto Sans TC（Static）"),
            FontSource::System(path) => shared.warn(format!(
                "未內嵌 Noto Sans TC，暫用系統字型 {path}；請把 Static 版 NotoSansTC-Regular.ttf 放到 assets/fonts/ 後重新建置"
            )),
            FontSource::Missing => {
                shared.error("Chinese font not found: put static NotoSansTC-Regular.ttf in assets/fonts/ and rebuild")
            }
        }
        shared.info(format!("設定檔：{}", AppConfig::path().display()));

        let mut password: String = String::new();
        let profile: &VpnProfile = &config.profile;
        if profile.remember_password && !profile.username.is_empty() {
            match credentials::load_password(&profile.server_host, &profile.username) {
                Ok(Some(saved)) => password = saved,
                Ok(None) => {}
                Err(err) => shared.warn(err),
            }
        }

        let backend: BackendHandle = BackendHandle::spawn(shared.clone(), config.rules.clone())?;
        let tray: Option<Tray> = Tray::new(cc, backend.sender());
        Ok(Self {
            shared,
            backend,
            config,
            password,
            show_password: false,
            tab: Tab::Connect,
            elevated: privilege::is_elevated(),
            draft: None,
            notice: None,
            tray,
        })
    }

    fn save_config(&self) {
        if let Err(err) = self.config.save() {
            self.shared.error(format!("儲存設定檔失敗：{err}"));
        }
    }

    /// 規則異動後：存檔並通知背景端重啟監聽。
    fn rules_changed(&self) {
        self.save_config();
        self.backend
            .send(UiCommand::ApplyRules(self.config.rules.clone()));
    }

    /// 送出連線。按鈕與密碼欄的 Enter 都只會走到這裡，且連線中直接忽略（防重複送出）。
    fn submit_connect(&mut self, status: &ConnStatus) {
        if matches!(
            status,
            ConnStatus::Connecting | ConnStatus::Reconnecting { .. } | ConnStatus::Connected { .. }
        ) {
            return;
        }
        let profile: &mut VpnProfile = &mut self.config.profile;
        profile.server_host = profile.server_host.trim().to_owned();
        profile.username = profile.username.trim().to_owned();

        let needs_login: bool = profile.backend != BackendKind::DetectOnly;
        if needs_login && (profile.username.is_empty() || self.password.is_empty()) {
            self.shared.error("請輸入 AD 帳號與密碼");
            return;
        }
        let needs_server: bool = matches!(
            profile.backend,
            BackendKind::FortiSsl | BackendKind::OpenFortiVpn
        );
        if needs_server && profile.server_host.is_empty() {
            self.shared.error("請輸入 VPN Server 位址");
            return;
        }

        if !profile.username.is_empty() {
            let result: Result<(), String> = if profile.remember_password {
                credentials::save_password(&profile.server_host, &profile.username, &self.password)
            } else {
                credentials::delete_password(&profile.server_host, &profile.username)
            };
            if let Err(err) = result {
                self.shared.warn(err);
            }
        }
        self.save_config();

        // 先在 UI 端標記為連線中，背景端收到指令前按鈕就已停用。
        self.shared.set_status(ConnStatus::Connecting);
        self.backend
            .send(UiCommand::Connect(Box::new(ConnectRequest {
                profile: self.config.profile.clone(),
                password: self.password.clone(),
            })));
    }

    // -----------------------------------------------------------------------
    // 連線頁籤
    // -----------------------------------------------------------------------

    fn ui_connect(&mut self, ui: &mut egui::Ui, status: &ConnStatus) {
        let busy: bool = matches!(
            status,
            ConnStatus::Connecting | ConnStatus::Reconnecting { .. } | ConnStatus::Connected { .. }
        );
        let mut submit: bool = false;

        ui.add_enabled_ui(!busy, |ui| {
            egui::Grid::new("connect_form")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    let profile: &mut VpnProfile = &mut self.config.profile;

                    ui.label("連線方式");
                    egui::ComboBox::from_id_salt("backend_kind")
                        .width(260.0)
                        .selected_text(profile.backend.label())
                        .show_ui(ui, |ui| {
                            for kind in BackendKind::available() {
                                ui.selectable_value(&mut profile.backend, kind, kind.label());
                            }
                        });
                    ui.end_row();

                    // 只顯示所選連線方式真正會用到的欄位，避免誤以為填了就有作用。
                    let backend: BackendKind = profile.backend;
                    let uses_server: bool = matches!(
                        backend,
                        BackendKind::FortiSsl | BackendKind::OpenFortiVpn | BackendKind::CustomCli
                    );
                    let uses_login: bool = backend != BackendKind::DetectOnly;
                    let uses_hint: bool = backend != BackendKind::FortiSsl;

                    if uses_server {
                    ui.label("VPN Server");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut profile.server_host)
                                .hint_text("主機名稱或 IP")
                                .desired_width(220.0),
                        );
                        ui.label("Port");
                        ui.add(egui::DragValue::new(&mut profile.server_port).range(1..=65535));
                    });
                    ui.end_row();
                    }

                    if uses_login {
                    ui.label("AD 帳號");
                    ui.add(egui::TextEdit::singleline(&mut profile.username).desired_width(220.0));
                    ui.end_row();

                    ui.label("AD 密碼");
                    let password_field: egui::Response = ui.add(
                        egui::TextEdit::singleline(&mut self.password)
                            .password(!self.show_password)
                            .desired_width(220.0),
                    );
                    // Enter 送出只在這一處判斷，並與按鈕共用同一個 submit 旗標。
                    if password_field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    ui.end_row();

                    ui.label("");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.show_password, "顯示密碼");
                        ui.checkbox(&mut profile.remember_password, "記住密碼（存入系統憑證庫）");
                    });
                    ui.end_row();
                    }

                    if uses_hint {
                    ui.label("VPN 網卡提示");
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.interface_hint)
                            .hint_text("留空自動偵測；可填網卡名稱或 IP 前綴，如 198.51.100.")
                            .desired_width(320.0),
                    );
                    ui.end_row();
                    }

                    ui.label("");
                    ui.checkbox(&mut profile.auto_reconnect, "斷線自動重新連線（最多 4 次）");
                    ui.end_row();

                    match profile.backend {
                        BackendKind::FortiSsl => {
                            ui.label("延遲上限");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut profile.latency_limit_ms)
                                        .range(0..=60_000)
                                        .speed(50)
                                        .suffix(" ms"),
                                );
                                ui.weak("連續 3 次超過就視為連線異常；0＝只顯示、不判斷");
                            });
                            ui.end_row();
                            ui.label("Realm");
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.realm)
                                    .hint_text("多數環境留空")
                                    .desired_width(220.0),
                            );
                            ui.end_row();
                            ui.label("信任憑證指紋");
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.trusted_cert_sha256)
                                    .hint_text("留空＝用系統信任鏈驗證；自簽憑證才需要填 SHA-256")
                                    .desired_width(320.0),
                            );
                            ui.end_row();
                        }
                        BackendKind::DetectOnly => {}
                        BackendKind::Rasdial => {
                            ui.label("VPN 連線名稱");
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.ras_entry)
                                    .hint_text("Windows「VPN 設定」中的連線名稱")
                                    .desired_width(320.0),
                            );
                            ui.end_row();
                        }
                        BackendKind::OpenFortiVpn => {
                            ui.label("額外參數");
                            ui.add(
                                egui::TextEdit::singleline(&mut profile.openfortivpn_extra_args)
                                    .hint_text("例如 --trusted-cert <hash>")
                                    .desired_width(320.0),
                            );
                            ui.end_row();
                        }
                        BackendKind::CustomCli => {
                            let cli = &mut profile.custom_cli;
                            ui.label("連線程式");
                            ui.add(egui::TextEdit::singleline(&mut cli.connect_program).desired_width(320.0));
                            ui.end_row();
                            ui.label("連線參數");
                            ui.add(
                                egui::TextEdit::singleline(&mut cli.connect_args)
                                    .hint_text("可用 {host} {port} {user}；密碼在環境變數 RUSTVPN_PASSWORD")
                                    .desired_width(320.0),
                            );
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(&mut cli.password_via_stdin, "同時把密碼寫入程式的標準輸入");
                            ui.end_row();
                            ui.label("中斷程式");
                            ui.add(
                                egui::TextEdit::singleline(&mut cli.disconnect_program)
                                    .hint_text("可留空（直接結束連線程式）")
                                    .desired_width(320.0),
                            );
                            ui.end_row();
                            ui.label("中斷參數");
                            ui.add(egui::TextEdit::singleline(&mut cli.disconnect_args).desired_width(320.0));
                            ui.end_row();
                        }
                    }
                });
        });

        match self.config.profile.backend {
            BackendKind::FortiSsl => {
                ui.weak("直接以帳號密碼登入 FortiGate。不建立虛擬網卡、不改路由表，整台電腦的對外 IP 不變。");
            }
            BackendKind::DetectOnly => {
                ui.weak("請先用原本的 VPN 用戶端連上 VPN（並關閉「所有流量走 VPN」），本工具只負責偵測網卡並分流。");
            }
            BackendKind::Rasdial => {
                ui.weak("該 VPN 連線需先啟用分割通道：Set-VpnConnection -Name \"<連線名稱>\" -SplitTunneling $true");
            }
            BackendKind::OpenFortiVpn => {
                ui.weak("會強制加上 --no-routes --no-dns；建立 ppp 介面需要 root 權限。");
            }
            BackendKind::CustomCli => {}
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new("連線").min_size(egui::vec2(96.0, 28.0)),
                )
                .clicked()
            {
                submit = true;
            }
            let can_disconnect: bool = !matches!(status, ConnStatus::Disconnected);
            if ui
                .add_enabled(
                    can_disconnect,
                    egui::Button::new("中斷連線").min_size(egui::vec2(96.0, 28.0)),
                )
                .clicked()
            {
                self.backend.send(UiCommand::Disconnect);
            }
        });
        if submit {
            self.submit_connect(status);
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("即時 Log");
            if ui.small_button("清除").clicked() {
                self.shared.clear_logs();
            }
        });
        self.ui_log(ui);
    }

    fn ui_log(&self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    // 持有狀態鎖期間只讀取 Log，不呼叫 self.shared 的其他方法。
                    let state = self.shared.lock();
                    for line in &state.logs {
                        let color: egui::Color32 = match line.level {
                            LogLevel::Info => ui.visuals().text_color(),
                            LogLevel::Warn => COLOR_BUSY,
                            LogLevel::Error => COLOR_ERROR,
                        };
                        ui.label(
                            egui::RichText::new(format!("{}  {}", line.time, line.text))
                                .monospace()
                                .color(color),
                        );
                    }
                });
        });
    }

    // -----------------------------------------------------------------------
    // 分流規則頁籤
    // -----------------------------------------------------------------------

    fn ui_rules(
        &mut self,
        ui: &mut egui::Ui,
        listeners: &HashMap<u64, ListenerStatus>,
        traffic: &HashMap<u64, (u64, u64)>,
    ) {
        ui.horizontal(|ui| {
            if ui.button("＋ 新增規則").clicked() {
                self.draft = Some(RuleDraft::new());
                self.notice = None;
            }
            if ui
                .button("流量歸零")
                .on_hover_text("把所有規則的流量統計歸零")
                .clicked()
            {
                self.shared.reset_traffic();
            }
            ui.weak("目標建議填 IP：網域名稱由系統 DNS（ISP）解析，內網名稱可能解析失敗。");
        });
        if let Some(notice) = &self.notice {
            ui.colored_label(COLOR_ERROR, notice);
        }
        ui.add_space(4.0);

        let mut action: Option<RuleAction> = None;
        egui::ScrollArea::horizontal()
            .id_salt("rules_scroll")
            .show(ui, |ui| {
                egui::Grid::new("rules_table")
                    .num_columns(8)
                    .striped(true)
                    .spacing([14.0, 8.0])
                    .show(ui, |ui| {
                        for header in [
                            "啟用",
                            "名稱",
                            "類型",
                            "本地監聽",
                            "目標",
                            "狀態",
                            "流量",
                            "操作",
                        ] {
                            ui.strong(header);
                        }
                        ui.end_row();

                        for (index, rule) in self.config.rules.iter_mut().enumerate() {
                            if ui.checkbox(&mut rule.enabled, "").changed() {
                                action = Some(RuleAction::Toggled);
                            }
                            ui.label(&rule.name);
                            ui.label(rule.kind.type_label());
                            let listen: Option<(String, u16)> = rule
                                .kind
                                .listen_endpoint()
                                .map(|(host, port)| (host.to_owned(), port));
                            match &listen {
                                Some((host, port)) => ui.monospace(format!("{host}:{port}")),
                                None => ui.label("—"),
                            };
                            ui.label(rule.kind.target_text());
                            match listeners.get(&rule.id) {
                                Some(ListenerStatus::Listening) => {
                                    ui.colored_label(COLOR_OK, "監聽中")
                                }
                                Some(ListenerStatus::Failed(reason)) => {
                                    ui.colored_label(COLOR_ERROR, "失敗").on_hover_text(reason)
                                }
                                None => ui.colored_label(COLOR_IDLE, "未啟動"),
                            };
                            match traffic.get(&rule.id) {
                                Some((up, down)) => ui
                                    .monospace(format!(
                                        "↑ {}　↓ {}",
                                        format_mb(*up),
                                        format_mb(*down)
                                    ))
                                    .on_hover_text(
                                        "上傳（本機 → VPN）與下載（VPN → 本機），程式開啟後累計",
                                    ),
                                None => ui.label("—"),
                            };
                            ui.horizontal(|ui| {
                                if let (
                                    RuleKind::PortForward {
                                        target_port,
                                        login_user,
                                        ..
                                    },
                                    Some((host, port)),
                                ) = (&rule.kind, &listen)
                                {
                                    // 依目標埠決定按鈕：SSH 開終端機、WinRM 開 PowerShell、80／443 開瀏覽器，其餘視為遠端桌面。
                                    if *target_port == ssh::SSH_PORT {
                                        if ui.button("啟動 SSH").clicked() {
                                            action = Some(RuleAction::LaunchSsh(
                                                host.clone(),
                                                *port,
                                                login_user.clone(),
                                            ));
                                        }
                                    } else if let Some(use_tls) = winrm::tls_for(*target_port) {
                                        if ui.button("啟動 WinRM").clicked() {
                                            action = Some(RuleAction::LaunchWinrm(
                                                host.clone(),
                                                *port,
                                                login_user.clone(),
                                                use_tls,
                                            ));
                                        }
                                    } else if *target_port == FTP_PORT {
                                        if ui.button("開啟 FTP").clicked() {
                                            action = Some(RuleAction::OpenWeb(
                                                web::FTP_SCHEME,
                                                host.clone(),
                                                *port,
                                            ));
                                        }
                                    } else if let Some(scheme) = web::scheme_for(*target_port) {
                                        if ui.button("開啟網頁").clicked() {
                                            action = Some(RuleAction::OpenWeb(
                                                scheme,
                                                host.clone(),
                                                *port,
                                            ));
                                        }
                                    } else if ui.button("啟動 RDP").clicked() {
                                        action = Some(RuleAction::LaunchRdp(host.clone(), *port));
                                    }
                                }
                                if ui.button("編輯").clicked() {
                                    action = Some(RuleAction::Edit(index));
                                }
                                if ui.button("刪除").clicked() {
                                    action = Some(RuleAction::Delete(index));
                                }
                            });
                            ui.end_row();
                        }
                    });
            });

        match action {
            Some(RuleAction::Toggled) => self.rules_changed(),
            Some(RuleAction::LaunchRdp(host, port)) => {
                // 監聽在 0.0.0.0 時，RDP 用戶端改連本機迴路位址。
                let host: String = if host == "0.0.0.0" {
                    "127.0.0.1".to_owned()
                } else {
                    host
                };
                match rdp::launch_rdp(&host, port) {
                    Ok(()) => {
                        self.notice = None;
                        self.shared
                            .info(format!("已啟動 RDP 用戶端 → {host}:{port}"));
                    }
                    Err(err) => self.notice = Some(err),
                }
            }
            Some(RuleAction::LaunchWinrm(host, port, user, use_tls)) => {
                // 監聽在 0.0.0.0 時，改連本機迴路位址。
                let host: String = if host == "0.0.0.0" {
                    "127.0.0.1".to_owned()
                } else {
                    host
                };
                match winrm::launch_winrm(&host, port, &user, use_tls) {
                    Ok(()) => {
                        self.notice = None;
                        self.shared
                            .info(format!("已開啟 WinRM 視窗 → {host}:{port}"));
                    }
                    Err(err) => self.notice = Some(err),
                }
            }
            Some(RuleAction::OpenWeb(scheme, host, port)) => {
                // 監聽在 0.0.0.0 時，瀏覽器改連本機迴路位址。
                let host: String = if host == "0.0.0.0" {
                    "127.0.0.1".to_owned()
                } else {
                    host
                };
                match web::open_local(scheme, &host, port) {
                    Ok(url) => {
                        self.notice = None;
                        self.shared.info(format!("已開啟 {url}"));
                    }
                    Err(err) => self.notice = Some(err),
                }
            }
            Some(RuleAction::LaunchSsh(host, port, user)) => {
                // 監聽在 0.0.0.0 時，SSH 改連本機迴路位址。
                let host: String = if host == "0.0.0.0" {
                    "127.0.0.1".to_owned()
                } else {
                    host
                };
                match ssh::launch_ssh(&host, port, &user) {
                    Ok(()) => {
                        self.notice = None;
                        self.shared.info(format!("已開啟 SSH 視窗 → {host}:{port}"));
                    }
                    Err(err) => self.notice = Some(err),
                }
            }
            Some(RuleAction::Edit(index)) => {
                self.draft = self.config.rules.get(index).map(RuleDraft::from_rule);
                self.notice = None;
            }
            Some(RuleAction::Delete(index)) => {
                if index < self.config.rules.len() {
                    self.config.rules.remove(index);
                    self.rules_changed();
                }
            }
            None => {}
        }

        self.ui_rule_editor(ui);
    }

    fn ui_rule_editor(&mut self, ui: &mut egui::Ui) {
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        let mut save: bool = false;
        let mut cancel: bool = false;

        ui.add_space(8.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(if draft.id.is_some() {
                "編輯規則"
            } else {
                "新增規則"
            });
            egui::Grid::new("rule_editor")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("類型");
                    egui::ComboBox::from_id_salt("draft_kind")
                        .width(280.0)
                        .selected_text(draft.kind.label())
                        .show_ui(ui, |ui| {
                            for kind in [
                                DraftKind::PortForward,
                                DraftKind::Socks5Proxy,
                                DraftKind::ProcessRule,
                            ] {
                                ui.selectable_value(&mut draft.kind, kind, kind.label());
                            }
                        });
                    ui.end_row();

                    ui.label("名稱");
                    ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(240.0));
                    ui.end_row();

                    if draft.kind != DraftKind::ProcessRule {
                        ui.label("本地監聽");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.listen_host)
                                    .desired_width(160.0),
                            );
                            ui.label("Port");
                            ui.add(egui::DragValue::new(&mut draft.listen_port).range(1..=65535));
                        });
                        ui.end_row();
                    }
                    if draft.kind == DraftKind::PortForward {
                        ui.label("目標");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.target_host)
                                    .hint_text("建議填 IP")
                                    .desired_width(160.0),
                            );
                            ui.label("Port");
                            ui.add(egui::DragValue::new(&mut draft.target_port).range(1..=65535));
                        });
                        ui.end_row();
                        if uses_login_user(draft.target_port) {
                            ui.label("登入帳號");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.login_user)
                                    .hint_text("「啟動 SSH」／「啟動 WinRM」用的帳號，可留空")
                                    .desired_width(240.0),
                            );
                            ui.end_row();
                        }
                    }
                    if draft.kind == DraftKind::ProcessRule {
                        ui.label("執行檔名稱");
                        ui.add(
                            egui::TextEdit::singleline(&mut draft.process_name)
                                .hint_text("例如 mstsc.exe（此類型目前僅保存設定，尚未生效）")
                                .desired_width(320.0),
                        );
                        ui.end_row();
                    }

                    ui.label("");
                    ui.checkbox(&mut draft.enabled, "啟用");
                    ui.end_row();
                });
            ui.horizontal(|ui| {
                save = ui.button("儲存").clicked();
                cancel = ui.button("取消").clicked();
            });
        });

        if cancel {
            self.draft = None;
            self.notice = None;
        } else if save {
            self.commit_draft();
        }
    }

    /// 把表單內容寫回規則清單。
    fn commit_draft(&mut self) {
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        let kind: RuleKind = match draft.build() {
            Ok(kind) => kind,
            Err(message) => {
                self.notice = Some(message);
                return;
            }
        };
        // 同一個本地 Port 不能被兩筆規則監聽。
        if let Some((_, port)) = kind.listen_endpoint() {
            let conflict: bool = self.config.rules.iter().any(|rule| {
                Some(rule.id) != draft.id
                    && rule
                        .kind
                        .listen_endpoint()
                        .is_some_and(|(_, other)| other == port)
            });
            if conflict {
                self.notice = Some(format!("本地 Port {port} 已被其他規則使用"));
                return;
            }
        }

        let name: String = draft.name.trim().to_owned();
        let enabled: bool = draft.enabled;
        match draft.id {
            Some(id) => {
                if let Some(rule) = self.config.rules.iter_mut().find(|rule| rule.id == id) {
                    rule.name = name;
                    rule.enabled = enabled;
                    rule.kind = kind;
                }
            }
            None => {
                let id: u64 = self.config.next_rule_id();
                self.config.rules.push(Rule {
                    id,
                    name,
                    enabled,
                    kind,
                });
            }
        }
        self.draft = None;
        self.notice = None;
        self.rules_changed();
    }
}

/// 狀態燈號。
fn status_light(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _response) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 6.0, color);
}

impl eframe::App for VpnApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 最小化時縮到系統匣：隱藏視窗（工作列按鈕一併消失），VPN 與轉發在背景繼續運作。
        // 之後由系統匣圖示的事件處理函式負責還原視窗。
        if let Some(tray) = &self.tray {
            if ctx.input(|input| input.viewport().minimized) == Some(true) {
                tray.hide_window();
            }
        }

        // 每一幀先取一份快照，之後的繪製不再持有狀態鎖。
        let (status, listeners, latency_ms): (
            ConnStatus,
            HashMap<u64, ListenerStatus>,
            Option<u32>,
        ) = {
            let state = self.shared.lock();
            (
                state.status.clone(),
                state.listeners.clone(),
                state.latency_ms,
            )
        };
        let traffic: HashMap<u64, (u64, u64)> = self.shared.traffic_snapshot();
        let (total_up, total_down): (u64, u64) = traffic
            .values()
            .fold((0, 0), |(up, down), (rule_up, rule_down)| {
                (up + rule_up, down + rule_down)
            });
        // 流量數字是背景持續累加的，連線中每秒重繪一次才看得到變化。
        if matches!(status, ConnStatus::Connected { .. }) {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("RustVPN");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Connect, "連線");
                ui.selectable_value(&mut self.tab, Tab::Rules, "分流規則");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.elevated {
                        ui.colored_label(COLOR_OK, "權限：系統管理員／root")
                            .on_hover_text("可建立虛擬網卡與使用底層攔截機制");
                    } else {
                        ui.colored_label(COLOR_BUSY, "權限：一般使用者")
                            .on_hover_text(
                                "port_forward 與 socks5_proxy 可正常使用；\n由本工具啟動 openfortivpn 或未來的 process_rule 需要系統管理員／root 權限",
                            );
                    }
                });
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| match &status {
                ConnStatus::Disconnected => {
                    status_light(ui, COLOR_IDLE);
                    ui.label("已斷線");
                }
                ConnStatus::Reconnecting { attempt, max } => {
                    status_light(ui, COLOR_BUSY);
                    ui.label(format!(
                        "連線中斷，自動重新連線中（第 {attempt}/{max} 次）…"
                    ));
                    ui.spinner();
                }
                ConnStatus::Connecting => {
                    status_light(ui, COLOR_BUSY);
                    ui.label("連線中…");
                    ui.spinner();
                }
                ConnStatus::Connected { ip, interface } => {
                    status_light(ui, COLOR_OK);
                    ui.label(format!("已連線　VPN IP：{ip}　網卡：{interface}"));
                    if let Some(latency) = latency_ms {
                        // 延遲燈號：150 ms 以內順暢、500 ms 以內尚可、以上明顯卡頓。
                        let color: egui::Color32 = match latency {
                            0..=150 => COLOR_OK,
                            151..=500 => COLOR_BUSY,
                            _ => COLOR_ERROR,
                        };
                        ui.colored_label(color, format!("延遲 {latency} ms"))
                            .on_hover_text("VPN 通道的來回延遲，每 5 秒量測一次");
                    }
                    ui.label(format!(
                        "流量 ↑ {}　↓ {}",
                        format_mb(total_up),
                        format_mb(total_down)
                    ))
                    .on_hover_text("所有規則經 VPN 的上傳與下載總量，程式開啟後累計");
                }
                ConnStatus::Failed(reason) => {
                    status_light(ui, COLOR_ERROR);
                    ui.colored_label(COLOR_ERROR, format!("連線失敗：{reason}"));
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Connect => self.ui_connect(ui, &status),
            Tab::Rules => self.ui_rules(ui, &listeners, &traffic),
        });
    }

    /// 視窗關閉：終止底層 VPN 子程序並釋放所有監聽中的 Socket，不留背景孤兒程序。
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.backend.shutdown();
    }
}
