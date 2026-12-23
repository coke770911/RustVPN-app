//! 認證與連線管理層：`VpnBackend` Trait 與各平台後端。
//!
//! 核心原則：任何後端都**不修改系統 `0.0.0.0/0` 預設路由**，整台電腦的對外 IP 維持 ISP。
//! 後端只負責「讓 VPN 虛擬網卡出現」並回報它的 IPv4，真正的分流由
//! `interface_proxy.rs` 的來源位址綁定完成。

use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

use crate::config::{BackendKind, VpnProfile};
use crate::interface_proxy::{detect_vpn_interface, list_ipv4_interfaces, Outbound, VpnInterface};
use crate::platform;
use crate::state::SharedHandle;

/// 等待 VPN 網卡出現的上限時間。
const INTERFACE_WAIT: Duration = Duration::from_secs(45);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 傳給自訂 CLI 子程序的密碼環境變數名稱。
const PASSWORD_ENV: &str = "RUSTVPN_PASSWORD";

#[derive(Debug, thiserror::Error)]
pub enum VpnError {
    #[error("找不到 VPN 虛擬網卡（{0}）")]
    InterfaceNotFound(String),
    #[error("無法啟動 {program}：{source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    Backend(String),
    /// 認證被伺服器拒絕（帳密錯誤、需要雙因子、IP 被封鎖…）。重試也不會成功。
    #[error("{0}")]
    Auth(String),
    #[error("此平台不支援 {0} 後端")]
    Unsupported(&'static str),
    #[error("設定不完整：{0}")]
    InvalidConfig(&'static str),
}

impl VpnError {
    /// 自動重連時是否值得再試：設定錯誤與認證被拒不重試，網路層的失敗才重試。
    pub fn is_retryable(&self) -> bool {
        !matches!(
            self,
            Self::Auth(_) | Self::InvalidConfig(_) | Self::Unsupported(_)
        )
    }
}

/// 一次連線請求。密碼只存在記憶體，不會落地。
pub struct ConnectRequest {
    pub profile: VpnProfile,
    pub password: String,
}

/// VPN 後端抽象。新增後端（例如 WireGuard、原生 SSL VPN）只要實作這個 Trait。
#[async_trait]
pub trait VpnBackend: Send {
    fn name(&self) -> &'static str;

    /// 建立連線並回報對外出口（VPN 虛擬網卡，或內建通道）。此 Future 被丟棄（使用者取消）後，
    /// 呼叫端會再呼叫 `disconnect` 清理，因此子程序要在啟動後立刻存進 `self`。
    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError>;

    /// 中斷連線並終止底層子程序。必須可重複呼叫。
    async fn disconnect(&mut self, shared: &SharedHandle) -> Result<(), VpnError>;

    /// 底層連線程序是否仍存活（沒有子程序的後端一律回傳 `true`）。
    fn is_alive(&mut self) -> bool {
        true
    }
}

/// 依設定建立對應的後端。
pub fn make_backend(kind: BackendKind) -> Result<Box<dyn VpnBackend>, VpnError> {
    match kind {
        BackendKind::FortiSsl => Ok(Box::new(crate::fortissl::FortiSslBackend::default())),
        BackendKind::DetectOnly => Ok(Box::new(DetectOnlyBackend)),
        BackendKind::CustomCli => Ok(Box::new(CustomCliBackend::default())),
        BackendKind::Rasdial => rasdial_backend(),
        BackendKind::OpenFortiVpn => openfortivpn_backend(),
    }
}

#[cfg(windows)]
fn rasdial_backend() -> Result<Box<dyn VpnBackend>, VpnError> {
    Ok(Box::new(RasdialBackend::default()))
}

#[cfg(not(windows))]
fn rasdial_backend() -> Result<Box<dyn VpnBackend>, VpnError> {
    Err(VpnError::Unsupported("rasdial"))
}

#[cfg(unix)]
fn openfortivpn_backend() -> Result<Box<dyn VpnBackend>, VpnError> {
    Ok(Box::new(OpenFortiVpnBackend::default()))
}

#[cfg(not(unix))]
fn openfortivpn_backend() -> Result<Box<dyn VpnBackend>, VpnError> {
    Err(VpnError::Unsupported("openfortivpn"))
}

// ---------------------------------------------------------------------------
// 共用工具
// ---------------------------------------------------------------------------

/// 輪詢等待 VPN 網卡出現；`child` 若提早以失敗結束就立即回報。
async fn await_interface(
    mut child: Option<&mut Child>,
    hint: &str,
    baseline: &[VpnInterface],
) -> Result<VpnInterface, VpnError> {
    let deadline: Instant = Instant::now() + INTERFACE_WAIT;
    loop {
        if let Some(found) = detect_vpn_interface(hint, Some(baseline)) {
            return Ok(found);
        }
        if let Some(process) = child.as_deref_mut() {
            if let Ok(Some(status)) = process.try_wait() {
                if !status.success() {
                    return Err(VpnError::Backend(format!("VPN 程序已結束（{status}）")));
                }
            }
        }
        if Instant::now() >= deadline {
            // 最後退一步：VPN 可能在連線前就已存在（沒有「新出現」的介面），改用名稱特徵猜測。
            return detect_vpn_interface(hint, None).ok_or_else(|| {
                VpnError::InterfaceNotFound(
                    "等待逾時，可在「VPN 網卡提示」填入網卡名稱或 IP 前綴".to_owned(),
                )
            });
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 把子程序的 stdout / stderr 逐行轉進 Log 視窗。
fn pump_output(child: &mut Child, shared: &SharedHandle, tag: &'static str) {
    if let Some(stdout) = child.stdout.take() {
        spawn_line_reader(stdout, shared.clone(), tag);
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_line_reader(stderr, shared.clone(), tag);
    }
}

fn spawn_line_reader<R>(reader: R, shared: SharedHandle, tag: &'static str)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader: BufReader<R> = BufReader::new(reader);
        let mut buffer: Vec<u8> = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // 以寬鬆方式解碼：Windows 主控台程式的輸出可能不是 UTF-8。
                    let text: String = String::from_utf8_lossy(&buffer).trim_end().to_owned();
                    if !text.is_empty() {
                        shared.info(format!("[{tag}] {text}"));
                    }
                }
            }
        }
    });
}

async fn kill_child(child: &mut Option<Child>) {
    if let Some(mut process) = child.take() {
        let _ = process.kill().await;
    }
}

fn expand_args(template: &str, profile: &VpnProfile) -> Vec<String> {
    template
        .split_whitespace()
        .map(|arg| {
            arg.replace("{host}", &profile.server_host)
                .replace("{port}", &profile.server_port.to_string())
                .replace("{user}", &profile.username)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 後端：只偵測已連線的 VPN 網卡（全平台）
// ---------------------------------------------------------------------------

/// 不啟動任何程式：使用者先用 FortiClient 等官方用戶端連上 VPN
/// （並在該用戶端關閉「全部流量走 VPN」），本工具只負責找出虛擬網卡並分流。
pub struct DetectOnlyBackend;

#[async_trait]
impl VpnBackend for DetectOnlyBackend {
    fn name(&self) -> &'static str {
        "偵測已連線網卡"
    }

    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError> {
        let hint: &str = request.profile.interface_hint.trim();
        match detect_vpn_interface(hint, None) {
            Some(found) => Ok(Outbound::Interface(found)),
            None => {
                let names: Vec<String> = list_ipv4_interfaces()
                    .into_iter()
                    .map(|iface| format!("{}（{}）", iface.name, iface.ip))
                    .collect();
                shared.info(format!("目前的 IPv4 介面：{}", names.join("、")));
                Err(VpnError::InterfaceNotFound(
                    "請先連上 VPN，或在「VPN 網卡提示」填入網卡名稱或 IP 前綴".to_owned(),
                ))
            }
        }
    }

    async fn disconnect(&mut self, _shared: &SharedHandle) -> Result<(), VpnError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 後端：Windows rasdial
// ---------------------------------------------------------------------------

/// Windows 內建 VPN（`rasdial <連線名稱> <帳號> <密碼>`）。
///
/// 前置作業：該 VPN 連線必須關閉「使用遠端網路的預設閘道」，
/// 例如 `Set-VpnConnection -Name "<連線名稱>" -SplitTunneling $true`，否則 Windows 會改寫預設路由。
/// 限制：`rasdial` 只能從命令列參數接收密碼，連線瞬間同機的其他程序看得到參數。
#[cfg(windows)]
#[derive(Default)]
pub struct RasdialBackend {
    entry: Option<String>,
}

#[cfg(windows)]
#[async_trait]
impl VpnBackend for RasdialBackend {
    fn name(&self) -> &'static str {
        "rasdial"
    }

    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError> {
        let profile: &VpnProfile = &request.profile;
        let entry: &str = profile.ras_entry.trim();
        if entry.is_empty() {
            return Err(VpnError::InvalidConfig("請填寫 rasdial 的 VPN 連線名稱"));
        }
        let baseline: Vec<VpnInterface> = list_ipv4_interfaces();
        self.entry = Some(entry.to_owned());

        shared.info(format!("執行 rasdial \"{entry}\" …"));
        let output: std::process::Output = platform::tokio_command("rasdial")
            .arg(entry)
            .arg(&profile.username)
            .arg(&request.password)
            .output()
            .await
            .map_err(|source| VpnError::Spawn {
                program: "rasdial".to_owned(),
                source,
            })?;
        if !output.status.success() {
            return Err(VpnError::Backend(format!(
                "rasdial 連線失敗（{}），請確認連線名稱與帳號密碼",
                output.status
            )));
        }
        await_interface(None, &profile.interface_hint, &baseline)
            .await
            .map(Outbound::Interface)
    }

    async fn disconnect(&mut self, shared: &SharedHandle) -> Result<(), VpnError> {
        if let Some(entry) = self.entry.take() {
            shared.info(format!("執行 rasdial \"{entry}\" /DISCONNECT"));
            platform::tokio_command("rasdial")
                .arg(&entry)
                .arg("/DISCONNECT")
                .output()
                .await
                .map_err(|source| VpnError::Spawn {
                    program: "rasdial".to_owned(),
                    source,
                })?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 後端：macOS / Linux openfortivpn
// ---------------------------------------------------------------------------

/// `openfortivpn <host>:<port> -u <user> --no-routes --no-dns`，密碼由標準輸入傳入。
///
/// `--no-routes` 與 `--no-dns` 為強制參數：不讓它改寫路由表與系統 DNS。
/// 建立 ppp 介面需要 root 權限。
#[cfg(unix)]
#[derive(Default)]
pub struct OpenFortiVpnBackend {
    child: Option<Child>,
}

#[cfg(unix)]
#[async_trait]
impl VpnBackend for OpenFortiVpnBackend {
    fn name(&self) -> &'static str {
        "openfortivpn"
    }

    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError> {
        let profile: &VpnProfile = &request.profile;
        let baseline: Vec<VpnInterface> = list_ipv4_interfaces();

        let mut command: Command = platform::tokio_command("openfortivpn");
        command
            .arg(format!("{}:{}", profile.server_host, profile.server_port))
            .arg("-u")
            .arg(&profile.username)
            .arg("--no-routes")
            .arg("--no-dns")
            .args(profile.openfortivpn_extra_args.split_whitespace())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        shared.info("啟動 openfortivpn（--no-routes --no-dns）…");
        let child: Child = command.spawn().map_err(|source| VpnError::Spawn {
            program: "openfortivpn".to_owned(),
            source,
        })?;
        let child: &mut Child = self.child.insert(child);
        pump_output(child, shared, "openfortivpn");

        if let Some(mut stdin) = child.stdin.take() {
            let line: String = format!("{}\n", request.password);
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|err| VpnError::Backend(format!("無法傳送密碼給 openfortivpn：{err}")))?;
        }
        await_interface(Some(child), &profile.interface_hint, &baseline)
            .await
            .map(Outbound::Interface)
    }

    async fn disconnect(&mut self, _shared: &SharedHandle) -> Result<(), VpnError> {
        kill_child(&mut self.child).await;
        Ok(())
    }

    fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// 後端：自訂 CLI（全平台，例如 FortiClient CLI）
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct CustomCliBackend {
    child: Option<Child>,
    disconnect: Option<(String, Vec<String>)>,
}

#[async_trait]
impl VpnBackend for CustomCliBackend {
    fn name(&self) -> &'static str {
        "自訂 CLI"
    }

    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError> {
        let profile: &VpnProfile = &request.profile;
        let program: &str = profile.custom_cli.connect_program.trim();
        if program.is_empty() {
            return Err(VpnError::InvalidConfig("請填寫自訂 CLI 的連線程式"));
        }
        let disconnect_program: &str = profile.custom_cli.disconnect_program.trim();
        self.disconnect = (!disconnect_program.is_empty()).then(|| {
            (
                disconnect_program.to_owned(),
                expand_args(&profile.custom_cli.disconnect_args, profile),
            )
        });

        let baseline: Vec<VpnInterface> = list_ipv4_interfaces();
        let mut command: Command = platform::tokio_command(program);
        command
            .args(expand_args(&profile.custom_cli.connect_args, profile))
            .env(PASSWORD_ENV, &request.password)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        shared.info(format!("啟動自訂 CLI：{program}"));
        let child: Child = command.spawn().map_err(|source| VpnError::Spawn {
            program: program.to_owned(),
            source,
        })?;
        let child: &mut Child = self.child.insert(child);
        pump_output(child, shared, "cli");

        if let Some(mut stdin) = child.stdin.take() {
            if profile.custom_cli.password_via_stdin {
                let line: String = format!("{}\n", request.password);
                stdin
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|err| VpnError::Backend(format!("無法傳送密碼給自訂 CLI：{err}")))?;
            }
            // stdin 在此關閉，避免子程序卡在等待輸入。
        }
        await_interface(Some(child), &profile.interface_hint, &baseline)
            .await
            .map(Outbound::Interface)
    }

    async fn disconnect(&mut self, shared: &SharedHandle) -> Result<(), VpnError> {
        let result: Result<(), VpnError> = match self.disconnect.take() {
            Some((program, args)) => {
                shared.info(format!("執行中斷指令：{program}"));
                platform::tokio_command(&program)
                    .args(args)
                    .output()
                    .await
                    .map(|_| ())
                    .map_err(|source| VpnError::Spawn { program, source })
            }
            None => Ok(()),
        };
        kill_child(&mut self.child).await;
        result
    }

    fn is_alive(&mut self) -> bool {
        // 有些 CLI 連上後就正常結束（由系統服務維持通道），只有「異常結束」才視為斷線。
        let exited: Option<std::process::ExitStatus> = match self.child.as_mut() {
            Some(child) => child.try_wait().ok().flatten(),
            None => None,
        };
        match exited {
            Some(status) => {
                self.child = None;
                status.success()
            }
            None => true,
        }
    }
}
