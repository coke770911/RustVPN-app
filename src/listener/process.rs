//! 第三階段（預留）：依應用程式自動分流。
//!
//! 未來可依作業系統接上實際的攔截機制，例如：
//! - Windows：WinDivert / ProxiFyre（需系統管理員權限，見 `build.rs` 的 UAC Manifest 說明）
//! - Linux：cgroup + 策略路由（`ip rule`）或 eBPF
//! - macOS：Network Extension（App Proxy Provider）
//!
//! 實作方式：新增一個實作 `ProcessInterceptor` 的型別，並讓 `default_interceptor()` 回傳它。

use crate::config::Rule;
use crate::interface_proxy::Outbound;

/// 把符合 `process_rule` 的應用程式流量導向 VPN 網卡的攔截器。
pub trait ProcessInterceptor: Send {
    /// 套用一筆 `process_rule`。失敗時回傳給使用者看的原因。
    fn install(&self, rule: &Rule, outbound: &Outbound) -> Result<(), String>;

    /// 移除先前套用的規則。
    #[allow(dead_code)] // 預留介面，接上實際攔截機制後才會用到
    fn uninstall(&self, rule_id: u64);
}

/// 尚未接上任何攔截機制時的預設實作：一律回報未支援。
pub struct NoopInterceptor;

impl ProcessInterceptor for NoopInterceptor {
    fn install(&self, _rule: &Rule, _outbound: &Outbound) -> Result<(), String> {
        Err("此版本尚未實作應用程式層級攔截，請改用 port_forward 或 socks5_proxy".to_owned())
    }

    fn uninstall(&self, _rule_id: u64) {}
}

pub fn default_interceptor() -> Box<dyn ProcessInterceptor> {
    Box::new(NoopInterceptor)
}
