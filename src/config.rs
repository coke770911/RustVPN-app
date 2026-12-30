//! 設定檔（`config.json`）的資料結構與讀寫。
//!
//! 注意：AD 密碼**不會**寫入此檔，而是交給 `credentials.rs` 存進系統憑證庫。

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::listener::ftp::FTP_PORT;

/// 設定檔格式版本，未來欄位有破壞性變更時遞增。
pub const CONFIG_VERSION: u32 = 7;
/// 預設範例規則使用的服務埠。
const SSH_PORT: u16 = 22;
const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;
const WINRM_HTTP_PORT: u16 = 5985;
const WINRM_HTTPS_PORT: u16 = 5986;
const SQL_SERVER_PORT: u16 = 1433;
const POSTGRESQL_PORT: u16 = 5432;
const MYSQL_PORT: u16 = 3306;
/// 範例規則的目標主機（保留給文件使用的位址，使用者要改成自己的主機）。
const EXAMPLE_TARGET: &str = "192.0.2.10";
/// 預設 RDP 規則的名稱。
const RDP_RULE_NAME: &str = "RDP";
/// 版本 6 以前預設規則名稱的結尾（例如「RDP 範例」），版本 7 起拿掉。
const LEGACY_NAME_SUFFIX: &str = " 範例";
/// 從這個設定檔版本開始，預設規則名稱不再帶「範例」。
const PLAIN_NAME_SINCE: u32 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub profile: VpnProfile,
    pub rules: Vec<Rule>,
    /// 預留：未來指定「走 VPN 的 DNS 伺服器」。目前尚未使用，網域名稱仍由系統 DNS 解析。
    pub vpn_dns: Option<String>,
}

/// 預設附帶的服務範例：（規則名稱、目標埠、建議的本地監聽埠、從哪個設定檔版本開始附帶）。
/// 本地埠避開瀏覽器封鎖的埠（例如 10080）。
const SERVICE_EXAMPLES: [(&str, u16, u16, u32); 9] = [
    ("SSH", SSH_PORT, 10022, 2),
    ("HTTP", HTTP_PORT, 18080, 2),
    ("HTTPS", HTTPS_PORT, 18443, 2),
    ("WinRM", WINRM_HTTP_PORT, 15985, 3),
    ("WinRM HTTPS", WINRM_HTTPS_PORT, 15986, 3),
    ("FTP", FTP_PORT, 10021, 4),
    ("SQL Server", SQL_SERVER_PORT, 11433, 5),
    ("PostgreSQL", POSTGRESQL_PORT, 15432, 5),
    ("MySQL", MYSQL_PORT, 13306, 6),
];

/// 範例轉發規則：本機 `listen_port` → 經 VPN → `target_host:target_port`。
fn example_rule(
    id: u64,
    name: &str,
    listen_port: u16,
    target_host: &str,
    target_port: u16,
) -> Rule {
    Rule {
        id,
        name: name.to_owned(),
        enabled: true,
        kind: RuleKind::PortForward {
            listen_host: "127.0.0.1".to_owned(),
            listen_port,
            target_host: target_host.to_owned(),
            target_port,
        },
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            profile: VpnProfile::default(),
            rules: {
                let mut rules: Vec<Rule> =
                    vec![example_rule(1, RDP_RULE_NAME, 13389, EXAMPLE_TARGET, 3389)];
                for (name, target_port, listen_port, _) in SERVICE_EXAMPLES {
                    let id: u64 = rules.len() as u64 + 1;
                    rules.push(example_rule(
                        id,
                        name,
                        listen_port,
                        EXAMPLE_TARGET,
                        target_port,
                    ));
                }
                rules.push(Rule {
                    id: rules.len() as u64 + 1,
                    name: "本地 SOCKS5".to_owned(),
                    enabled: true,
                    kind: RuleKind::Socks5Proxy {
                        listen_host: "127.0.0.1".to_owned(),
                        listen_port: 1080,
                    },
                });
                rules
            },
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

    /// 把舊版設定檔升級到目前的版本。
    ///
    /// 補上舊版之後才加入的範例規則（版本 2：SSH、HTTP、HTTPS；版本 3：WinRM；版本 4：FTP；版本 5：SQL Server、PostgreSQL；版本 6：MySQL）。
    /// 已經有相同目標埠的轉發規則就不補；目標主機沿用第一條 port forward 規則的主機，
    /// 讓既有使用者不必重填。每個範例只在跨過它的版本時補一次，之後刪掉不會再長回來。
    ///
    /// 版本 7：預設規則名稱拿掉結尾的「範例」（「RDP 範例」→「RDP」）。
    /// 只改名稱與舊版預設值完全相同的規則，使用者自己取的名稱不動。
    fn migrate(&mut self) {
        if self.version < PLAIN_NAME_SINCE {
            for rule in &mut self.rules {
                let renamed: Option<&str> = std::iter::once(RDP_RULE_NAME)
                    .chain(SERVICE_EXAMPLES.iter().map(|example| example.0))
                    .find(|name| rule.name.strip_suffix(LEGACY_NAME_SUFFIX) == Some(*name));
                if let Some(name) = renamed {
                    rule.name = name.to_owned();
                }
            }
        }
        if self.version < CONFIG_VERSION {
            let mut target_ports: Vec<u16> = Vec::new();
            let mut first_target: Option<String> = None;
            let mut used_ports: Vec<u16> = Vec::new();
            for rule in &self.rules {
                if let Some((_, port)) = rule.kind.listen_endpoint() {
                    used_ports.push(port);
                }
                if let RuleKind::PortForward {
                    target_host,
                    target_port,
                    ..
                } = &rule.kind
                {
                    target_ports.push(*target_port);
                    first_target.get_or_insert_with(|| target_host.clone());
                }
            }
            let target: String = first_target.unwrap_or_else(|| EXAMPLE_TARGET.to_owned());
            for (name, target_port, preferred, since) in SERVICE_EXAMPLES {
                if self.version >= since || target_ports.contains(&target_port) {
                    continue;
                }
                // 建議的本地埠被占用時，往後找一個空的。
                let free_port: Option<u16> = (preferred..=preferred.saturating_add(100))
                    .find(|port| !used_ports.contains(port));
                if let Some(listen_port) = free_port {
                    let id: u64 = self.rules.iter().map(|rule| rule.id).max().unwrap_or(0) + 1;
                    self.rules
                        .push(example_rule(id, name, listen_port, &target, target_port));
                    used_ports.push(listen_port);
                }
            }
        }
        self.version = CONFIG_VERSION;
    }

    /// 讀取設定；檔案不存在時回傳預設值，格式錯誤時回傳錯誤訊息與預設值。
    pub fn load() -> (Self, Option<String>) {
        let path: PathBuf = Self::path();
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<AppConfig>(&text) {
                Ok(mut config) => {
                    config.migrate();
                    (config, None)
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_rdp_ssh_web_and_socks5_rules() {
        let config: AppConfig = AppConfig::default();
        let targets: Vec<String> = config
            .rules
            .iter()
            .map(|rule| rule.kind.target_text())
            .collect();
        assert_eq!(
            &targets[..6],
            [
                "192.0.2.10:3389",
                "192.0.2.10:22",
                "192.0.2.10:80",
                "192.0.2.10:443",
                "192.0.2.10:5985",
                "192.0.2.10:5986"
            ]
        );
        let ids: Vec<u64> = config.rules.iter().map(|rule| rule.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(targets[9], "192.0.2.10:3306");
        assert_eq!(
            config.rules[9].kind.listen_endpoint(),
            Some(("127.0.0.1", 13306))
        );
        assert_eq!(targets[7], "192.0.2.10:1433");
        assert_eq!(targets[8], "192.0.2.10:5432");
        assert_eq!(
            config.rules[8].kind.listen_endpoint(),
            Some(("127.0.0.1", 15432))
        );
        assert_eq!(
            config.rules[7].kind.listen_endpoint(),
            Some(("127.0.0.1", 11433))
        );
    }

    #[test]
    fn migration_adds_missing_examples_once_and_reuses_first_target() {
        let old: &str = r#"{"version":1,"profile":{},"rules":[
            {"id":5,"name":"RDP","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":10022,"target_host":"198.51.100.7","target_port":3389},
            {"id":6,"name":"網站","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":8443,"target_host":"198.51.100.8","target_port":443}
        ]}"#;
        let mut config: AppConfig = serde_json::from_str(old).expect("舊版設定檔應可解析");
        config.migrate();
        assert_eq!(config.version, CONFIG_VERSION);
        // 已有 443 的規則，所以補 SSH、HTTP、兩筆 WinRM、FTP、SQL Server、PostgreSQL 與 MySQL
        assert_eq!(config.rules.len(), 10);
        assert_eq!(config.rules[9].kind.target_text(), "198.51.100.7:3306");
        assert_eq!(config.rules[7].kind.target_text(), "198.51.100.7:1433");
        assert_eq!(config.rules[8].kind.target_text(), "198.51.100.7:5432");
        assert_eq!(config.rules[6].kind.target_text(), "198.51.100.7:21");
        assert_eq!(config.rules[4].kind.target_text(), "198.51.100.7:5985");
        assert_eq!(
            config.rules[5].kind.listen_endpoint(),
            Some(("127.0.0.1", 15986))
        );
        let ssh: &Rule = &config.rules[2];
        assert_eq!(ssh.id, 7);
        assert_eq!(ssh.kind.target_text(), "198.51.100.7:22");
        // 10022 已被占用，改用下一個空的埠
        assert_eq!(ssh.kind.listen_endpoint(), Some(("127.0.0.1", 10023)));
        let http: &Rule = &config.rules[3];
        assert_eq!(http.id, 8);
        assert_eq!(http.kind.target_text(), "198.51.100.7:80");
        assert_eq!(http.kind.listen_endpoint(), Some(("127.0.0.1", 18080)));

        // 再跑一次不會重複新增
        config.migrate();
        assert_eq!(config.rules.len(), 10);
    }

    #[test]
    fn migration_from_version_2_only_adds_newer_examples_and_ignores_removed_field() {
        // 版本 2 的使用者把 HTTP 範例刪掉了：升級時不可以再補回來。
        // 舊版的登入帳號欄位（ssh_user／login_user）已移除，讀到時直接忽略。
        let old: &str = r#"{"version":2,"profile":{},"rules":[
            {"id":1,"name":"SSH","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":10022,"target_host":"198.51.100.7","target_port":22,
             "ssh_user":"your.account"}
        ]}"#;
        let mut config: AppConfig = serde_json::from_str(old).expect("版本 2 設定檔應可解析");
        config.migrate();
        let targets: Vec<String> = config
            .rules
            .iter()
            .map(|rule| rule.kind.target_text())
            .collect();
        assert_eq!(
            targets,
            [
                "198.51.100.7:22",
                "198.51.100.7:5985",
                "198.51.100.7:5986",
                "198.51.100.7:21",
                "198.51.100.7:1433",
                "198.51.100.7:5432",
                "198.51.100.7:3306"
            ]
        );
        let text: String = serde_json::to_string(&config).expect("序列化");
        assert!(!text.contains("ssh_user"));
        assert!(!text.contains("login_user"));
    }

    #[test]
    fn migration_removes_example_suffix_from_default_names_only() {
        let old: &str = r#"{"version":6,"profile":{},"rules":[
            {"id":1,"name":"RDP 範例","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":13389,"target_host":"198.51.100.7","target_port":3389},
            {"id":2,"name":"SQL Server 範例","enabled":false,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":11433,"target_host":"198.51.100.7","target_port":1433},
            {"id":3,"name":"我的範例","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":18080,"target_host":"198.51.100.7","target_port":80},
            {"id":4,"name":"測試機 範例","enabled":true,"type":"port_forward",
             "listen_host":"127.0.0.1","listen_port":10022,"target_host":"198.51.100.7","target_port":22}
        ]}"#;
        let mut config: AppConfig = serde_json::from_str(old).expect("版本 6 設定檔應可解析");
        config.migrate();
        assert_eq!(config.version, CONFIG_VERSION);
        let names: Vec<&str> = config.rules.iter().map(|rule| rule.name.as_str()).collect();
        // 只有名稱與舊版預設值完全相同的才改；其餘欄位（例如停用狀態）不動，也不會多補規則。
        assert_eq!(names, ["RDP", "SQL Server", "我的範例", "測試機 範例"]);
        assert!(!config.rules[1].enabled);
    }

    #[test]
    fn default_rule_names_have_no_example_suffix() {
        let config: AppConfig = AppConfig::default();
        assert!(config.rules.iter().all(|rule| !rule.name.contains("範例")));
        assert_eq!(config.rules[0].name, "RDP");
        assert_eq!(config.rules[7].name, "SQL Server");
    }

    #[test]
    fn migration_keeps_existing_examples() {
        let mut config: AppConfig = AppConfig::default();
        config.version = 1;
        config.migrate();
        assert_eq!(config.rules.len(), 11);
    }
}
