//! 設定檔（`config.json`）的資料結構與讀寫。
//!
//! 注意：AD 密碼**不會**寫入此檔，而是交給 `credentials.rs` 存進系統憑證庫。

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 設定檔格式版本，未來欄位有破壞性變更時遞增。
pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub profile: VpnProfile,
    pub rules: Vec<Rule>,
    /// 預留：未來指定「走 VPN 的 DNS 伺服器」。目前尚未使用，網域名稱仍由系統 DNS 解析。
    pub vpn_dns: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            profile: VpnProfile::default(),
            rules: vec![
                Rule {
                    id: 1,
                    name: "RDP 範例".to_owned(),
                    enabled: true,
                    kind: RuleKind::PortForward {
                        listen_host: "127.0.0.1".to_owned(),
                        listen_port: 13389,
                        target_host: "192.0.2.10".to_owned(),
                        target_port: 3389,
                    },
                },
                Rule {
                    id: 2,
                    name: "本地 SOCKS5".to_owned(),
                    enabled: true,
                    kind: RuleKind::Socks5Proxy {
                        listen_host: "127.0.0.1".to_owned(),
                        listen_port: 1080,
                    },
                },
            ],
            vpn_dns: None,
        }
    }
}

/// VPN 連線設定（不含密碼）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnProfile {
    pub server_host: String,
    pub server_port: u16,
    pub username: String,
    pub remember_password: bool,
    /// 連線中斷後自動重新連線（最多 4 次；帳密被拒不重試）。
    pub auto_reconnect: bool,
    /// 內建 FortiGate 後端：通道延遲上限（毫秒）。連續 3 次量測超過就視為連線異常並中斷
    /// （搭配 `auto_reconnect` 會自動重連）。0 代表只顯示延遲、不做判斷。
    pub latency_limit_ms: u32,
    pub backend: BackendKind,
    /// 內建 FortiGate 後端：認證領域（Realm），多數環境留空。
    pub realm: String,
    /// 內建 FortiGate 後端：信任的伺服器憑證 SHA-256 指紋（自簽憑證用）。
    /// 留空則以系統信任鏈驗證憑證。
    pub trusted_cert_sha256: String,
    /// VPN 網卡提示：可填網卡名稱的一部分（如 `ppp`、`Fortinet`），或 IP 前綴（如 `198.51.100.`）。
    /// 留空則自動偵測。
    pub interface_hint: String,
    /// Windows `rasdial` 使用的 VPN 連線名稱（電話簿項目）。
    pub ras_entry: String,
    /// openfortivpn 的額外參數（以空白分隔，例如 `--trusted-cert <hash>`）。
    pub openfortivpn_extra_args: String,
    pub custom_cli: CustomCli,
}

impl Default for VpnProfile {
    fn default() -> Self {
        Self {
            server_host: String::new(),
            server_port: 443,
            username: String::new(),
            remember_password: false,
            auto_reconnect: true,
            latency_limit_ms: 2000,
            backend: BackendKind::FortiSsl,
            realm: String::new(),
            trusted_cert_sha256: String::new(),
            interface_hint: String::new(),
            ras_entry: String::new(),
            openfortivpn_extra_args: String::new(),
            custom_cli: CustomCli::default(),
        }
    }
}

/// 自訂 CLI 後端（例如 FortiClient CLI）。
///
/// 參數以空白分隔，可用佔位符 `{host}`、`{port}`、`{user}`。
/// 密碼不會出現在命令列：一律放在子程序的環境變數 `RUSTVPN_PASSWORD`，
/// 勾選 `password_via_stdin` 時另外寫入子程序的標準輸入。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCli {
    pub connect_program: String,
    pub connect_args: String,
    pub disconnect_program: String,
    pub disconnect_args: String,
    pub password_via_stdin: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// 內建的 FortiGate SSL VPN 用戶端：不建立虛擬網卡、不需要系統管理員權限。
    FortiSsl,
    /// 不啟動任何程式，只偵測「已連線」的 VPN 虛擬網卡。
    DetectOnly,
    /// Windows 內建 `rasdial`。
    Rasdial,
    /// macOS / Linux 的 `openfortivpn`（強制 `--no-routes`）。
    OpenFortiVpn,
    /// 使用者自訂的 CLI。
    CustomCli,
}

impl BackendKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::FortiSsl => "FortiGate SSL VPN（內建）",
            Self::DetectOnly => "偵測已連線的 VPN 網卡",
            Self::Rasdial => "rasdial（Windows 內建 VPN）",
            Self::OpenFortiVpn => "openfortivpn（--no-routes）",
            Self::CustomCli => "自訂 CLI",
        }
    }

    /// 目前平台可用的後端。
    pub fn available() -> Vec<BackendKind> {
        let mut kinds: Vec<BackendKind> = vec![Self::FortiSsl, Self::DetectOnly];
        if cfg!(windows) {
            kinds.push(Self::Rasdial);
        }
        if cfg!(unix) {
            kinds.push(Self::OpenFortiVpn);
        }
        kinds.push(Self::CustomCli);
        kinds
    }
}

/// 一筆分流規則。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    #[serde(flatten)]
    pub kind: RuleKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuleKind {
    /// 第一階段：本地 Port 轉發，`listen` → 經 VPN 網卡 → `target`。
    /// `target_host` 建議填 IP（網域名稱會用系統 DNS 解析，通常走 ISP，內網名稱可能解析失敗）。
    PortForward {
        listen_host: String,
        listen_port: u16,
        target_host: String,
        target_port: u16,
    },
    /// 第二階段：本地 SOCKS5 Proxy，所有連線一律從 VPN 網卡送出。
    Socks5Proxy {
        listen_host: String,
        listen_port: u16,
    },
    /// 第三階段（預留）：依應用程式自動分流，需接上 `ProcessInterceptor` 實作才會生效。
    ProcessRule {
        matcher: ProcessMatch,
        action: ProcessAction,
    },
}

impl RuleKind {
    pub fn type_label(&self) -> &'static str {
        match self {
            Self::PortForward { .. } => "port_forward",
            Self::Socks5Proxy { .. } => "socks5_proxy",
            Self::ProcessRule { .. } => "process_rule（預留）",
        }
    }

    /// 本地監聽位址（`process_rule` 沒有）。
    pub fn listen_endpoint(&self) -> Option<(&str, u16)> {
        match self {
            Self::PortForward {
                listen_host,
                listen_port,
                ..
            }
            | Self::Socks5Proxy {
                listen_host,
                listen_port,
            } => Some((listen_host.as_str(), *listen_port)),
            Self::ProcessRule { .. } => None,
        }
    }

    pub fn target_text(&self) -> String {
        match self {
            Self::PortForward {
                target_host,
                target_port,
                ..
            } => format!("{target_host}:{target_port}"),
            Self::Socks5Proxy { .. } => "（由用戶端指定）".to_owned(),
            Self::ProcessRule { matcher, action } => {
                let how: &str = match action {
                    ProcessAction::ViaVpn => "走 VPN",
                    ProcessAction::Direct => "直連",
                };
                match matcher {
                    ProcessMatch::ExeName(name) => format!("{name} → {how}"),
                    ProcessMatch::ExePath(path) => format!("{path} → {how}"),
                }
            }
        }
    }
}

/// `process_rule` 的比對條件（預留）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", content = "value", rename_all = "snake_case")]
pub enum ProcessMatch {
    /// 依執行檔名稱，例如 `mstsc.exe`。
    ExeName(String),
    /// 依執行檔完整路徑。
    ExePath(String),
}

/// `process_rule` 的處理方式（預留）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessAction {
    ViaVpn,
    Direct,
}

impl AppConfig {
    /// 設定檔路徑：`<系統設定目錄>/RustVPN/config.json`。
    pub fn path() -> PathBuf {
        let base: PathBuf = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("RustVPN").join("config.json")
    }

    /// 讀取設定；檔案不存在時回傳預設值，格式錯誤時回傳錯誤訊息與預設值。
    pub fn load() -> (Self, Option<String>) {
        let path: PathBuf = Self::path();
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<AppConfig>(&text) {
                Ok(config) => (config, None),
                Err(err) => (
                    Self::default(),
                    Some(format!("設定檔格式錯誤，已改用預設值：{err}")),
                ),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Self::default(), None),
            Err(err) => (
                Self::default(),
                Some(format!("無法讀取設定檔，已改用預設值：{err}")),
            ),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path: PathBuf = Self::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text: String = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(path, text)
    }

    pub fn next_rule_id(&self) -> u64 {
        self.rules.iter().map(|rule| rule.id).max().unwrap_or(0) + 1
    }
}
