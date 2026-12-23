# RustVPN 分流客戶端

目前版本：`0.1.3`

以 **Rust + eframe / egui** 開發的跨平台（Windows / macOS / Linux）桌面 VPN 客戶端，操作體驗類似 FortiClient，
核心特色是 **Application-Level Split Tunneling（應用程式層級分離通道）**：

- 連上 VPN 後，整台電腦的對外 IP **仍是原本的 ISP IP**（不修改 `0.0.0.0/0` 預設路由）。
- 只有你指定的流量（例如 RDP 3389）會從 VPN 網卡送出。

有兩種做法，轉發層（`Outbound`）會自動選用：

- **內建 FortiGate SSL VPN（預設）**：程式自己登入並建立 PPP over TLS 通道，通道內的封包由使用者空間的 TCP/IP 堆疊（smoltcp）處理。
  **不建立虛擬網卡、不需要系統管理員權限、路由表一筆都不會變。**
- **綁定既有的 VPN 網卡**：對外 TCP Socket 在 `connect()` 之前先 `bind()` 到 VPN 虛擬網卡的 IPv4，封包就只從 VPN 介面送出。

## 文件

- [操作說明書](docs/USER_GUIDE.md)：安裝、連線、設定規則、疑難排解
- [架構文件](docs/ARCHITECTURE.md)：模組分工、執行緒模型、內建 FortiGate 後端的運作方式
- [規劃文件](docs/PLAN.md)：目標、各階段範圍、待辦事項、設計決策與風險
- [專案代理規則](CLAUDE.md)：給 AI 代理與協作者的開發規範（機密處理、設計原則、發布流程）

## 目錄結構

```
RustVPN-app/
├─ Cargo.toml
├─ CLAUDE.md                 專案代理規則
├─ LICENSE                   MIT 授權
├─ .cargo/config.toml        Windows 靜態連結 C 執行階段
├─ docs/                     操作說明書、架構文件、規劃文件
├─ installer/rustvpn.iss     Inno Setup 安裝檔腳本
├─ build.rs                  字型偵測（cfg embedded_font）＋ Windows UAC Manifest（預留）
├─ assets/fonts/             放 Static 版 NotoSansTC-Regular.ttf
├─ scripts/
│  ├─ fetch-font.ps1         自動下載字型
│  └─ build-installer.ps1    建置 Windows 安裝檔
└─ src/
   ├─ main.rs                進入點、eframe 視窗設定
   ├─ app.rs                 egui 介面、setup_custom_fonts
   ├─ runtime.rs             eframe ⇄ tokio 橋接（背景執行緒、UiCommand、控制迴圈）
   ├─ state.rs               共用狀態 Arc<Mutex<AppState>> ＋ request_repaint
   ├─ config.rs              config.json 結構（規則、process_rule 枚舉、vpn_dns 預留）
   ├─ credentials.rs         keyring：AD 密碼存入系統憑證庫
   ├─ vpn_manager.rs         VpnBackend Trait 與各平台後端
   ├─ interface_proxy.rs     VPN 網卡偵測、socket2 綁定、Outbound（對外出口抽象）
   ├─ fortissl/              內建 FortiGate SSL VPN 後端
   │  ├─ mod.rs              FortiSslBackend、通道主迴圈（保活、封包搬運）
   │  ├─ http.rs             TLS 連線、憑證驗證／指紋、登入取得 Cookie
   │  ├─ ppp.rs              通道框架、LCP／IPCP 協商（純邏輯）
   │  └─ netstack.rs         使用者空間 TCP/IP 堆疊（smoltcp）與虛擬連線
   ├─ listener/
   │  ├─ mod.rs              ListenerSet、共用 accept 迴圈
   │  ├─ port_forward.rs     第一階段：Local Port Forwarder
   │  ├─ socks5.rs           第二階段：本地 SOCKS5 Proxy
   │  └─ process.rs          第三階段（預留）：ProcessInterceptor Trait
   └─ platform/
      ├─ mod.rs              隱藏主控台視窗的 Command（CREATE_NO_WINDOW）
      ├─ privilege.rs        Administrator / root 權限判斷
      ├─ rdp.rs              一鍵啟動 RDP（mstsc / Windows App / xfreerdp…）
      └─ tray.rs             系統匣圖示（Windows：最小化時縮到系統匣）
```

## 建置

1. 安裝 Rust（<https://rustup.rs>）。Windows 另需 Visual Studio 的「使用 C++ 的桌面開發」工作負載。
2. **放置字型**（字型檔不在版控內，需自行取得）：把 **Static（靜態）** 版的 `NotoSansTC-Regular.ttf` 放到 `assets/fonts/`。
   - 從 <https://fonts.google.com/noto/specimen/Noto+Sans+TC> 下載後，取壓縮檔內 `static/NotoSansTC-Regular.ttf`。
   - **不要**用 `NotoSansTC-VariableFont_wght.ttf`（可變字型），`egui` 渲染會異常。
   - 或執行 `pwsh -File scripts/fetch-font.ps1` 自動下載。
   - 沒放字型也能編譯，但不會內嵌，執行時改用系統中文字型（建置時會有警告）。
3. 建置與執行：

```powershell
cargo run --release
```

Linux 需要的系統套件（Debian / Ubuntu）：`libdbus-1-dev pkg-config`（keyring 的 Secret Service）以及 eframe 所需的 `libxkbcommon-dev libwayland-dev libgl1-mesa-dev`。

### 製作 Windows 安裝檔

需要 [Inno Setup 6](https://jrsoftware.org/isinfo.php)（`winget install JRSoftware.InnoSetup`）：

```powershell
pwsh -File scripts/build-installer.ps1
```

產出 `dist/RustVPN-Setup-<版本>.exe`，版本號取自 `Cargo.toml`。預設為「只為目前使用者安裝」，不需要系統管理員權限。
執行檔靜態連結 C 執行階段，目標電腦不需要另外安裝 VC++ 可轉散發套件。安裝檔沒有數位簽章。

### 測試

```powershell
cargo test
```

涵蓋 PPP 協商（模擬 FortiGate 分配位址）、使用者空間網路堆疊的端對端收送、port forward 與 SOCKS5。
另有一個預設略過的唯讀連線檢查（不送帳密，只驗證 TLS 與 HTTP 解析），需自行指定閘道：

```powershell
$env:RUSTVPN_TEST_HOST = "vpn.example.com"; cargo test -- --ignored live_gateway
```

### 以系統管理員權限執行（Windows UAC Manifest）

目前的 `port_forward` 與 `socks5_proxy` 用一般使用者權限即可。未來接上 WinDivert 等底層攔截時需要系統管理員權限，可用：

```powershell
cargo build --release --features uac-manifest
```

`build.rs` 會把 `requireAdministrator` Manifest 嵌入執行檔，啟動時由 Windows 跳出 UAC 提示。
介面右上角會顯示目前權限（系統管理員／root 或一般使用者）。

## 使用方式

### 連線頁籤

| 連線方式 | 平台 | 說明 |
| --- | --- | --- |
| FortiGate SSL VPN（內建） | 全部 | 填 VPN Server、Port、AD 帳號密碼即可連線，操作同 FortiClient。不需要系統管理員權限。 |
| 偵測已連線的 VPN 網卡 | 全部 | 先用原本的 VPN 用戶端（如 FortiClient）連線，本工具只找出虛擬網卡並分流。**原用戶端需設定為不接管全部流量。** |
| rasdial | Windows | 呼叫 `rasdial "<連線名稱>" <帳號> <密碼>`。需先 `Set-VpnConnection -Name "<連線名稱>" -SplitTunneling $true`。 |
| openfortivpn | macOS / Linux | 強制加上 `--no-routes --no-dns`，密碼由標準輸入傳入。需 root。 |
| 自訂 CLI | 全部 | 例如 FortiClient CLI。參數可用 `{host}` `{port}` `{user}`；密碼放在子程序環境變數 `RUSTVPN_PASSWORD`，可選擇另寫入標準輸入。 |

- **信任憑證指紋**（內建後端）：伺服器憑證預設以系統信任鏈驗證。自簽憑證驗證失敗時，錯誤訊息會附上該憑證的 SHA-256 指紋，
  核對無誤後填入此欄即可（之後只接受指紋完全相同的憑證）。
- **VPN 網卡提示**（其他後端）：留空時自動偵測（連線後新出現的介面，或名稱含 `ppp` / `tun` / `forti` / `vpn` 等）。
  偵測不到時填網卡名稱的一部分或 IP 前綴（例如 `198.51.100.`）。
- **記住密碼**：存入 Windows Credential Manager / macOS Keychain / Linux Secret Service，**不會寫入 `config.json`**。
- **最小化縮到系統匣**（Windows）：按最小化後視窗收到系統匣，VPN 在背景繼續運作；左鍵點圖示還原，右鍵選單可中斷連線或結束。
- 視窗關閉或按「中斷連線」時，會終止底層 VPN 子程序並釋放所有監聽中的 Socket。
- 背景每 5 秒檢查一次連線，VPN 網卡消失或通道中斷就自動停止所有轉發。內建後端每 5 秒送一次保活封包，30 秒沒有回應視為斷線。
- **斷線自動重連**：連線中斷後依序等待 3、10、30、60 秒重試，最多 4 次。帳密被拒、IP 被封鎖這類失敗不重試（避免反覆送出錯誤帳密）。
  使用者主動按「中斷連線」不會觸發重連。
- **延遲顯示與判斷**（內建後端）：狀態列顯示通道的來回延遲（ms），每 5 秒量測一次。
  「延遲上限」預設 2000 ms，連續 3 次超過就視為連線異常並中斷（搭配自動重連會重新連線）；設為 0 則只顯示、不判斷。

### 分流規則頁籤

| 類型 | 說明 |
| --- | --- |
| `port_forward` | 本地 Port → 經 VPN → 固定目標，例如 `127.0.0.1:13389` → `192.0.2.10:3389`。每列有「啟動 RDP」按鈕。 |
| `socks5_proxy` | 本地 SOCKS5（無認證、CONNECT、IPv4／網域名稱），例如 `127.0.0.1:1080`；連進來的流量一律從 VPN 網卡送出。 |
| `process_rule` | **預留**：只保存設定，尚未生效。待實作 `ProcessInterceptor`（WinDivert / ProxiFyre 等）。 |

規則在 VPN 連線後才開始監聽；新增／編輯／刪除會立即存檔並重啟監聽。

### 確認分流是否生效

連線後分別查詢直連與經 SOCKS5 的對外 IP，兩者應該不同（後者是 VPN 分配的位址）：

```powershell
curl.exe https://api.ipify.org
```

```powershell
curl.exe --socks5 127.0.0.1:1080 https://api.ipify.org
```

RDP 要走 VPN，必須連規則的本地監聽位址（例如 `127.0.0.1:13389`），不是直接連目標主機。

### 設定檔

位置：`<系統設定目錄>/RustVPN/config.json`（Windows 為 `%APPDATA%\RustVPN\config.json`），啟動時會顯示在 Log。

```json
{
  "version": 1,
  "profile": {
    "server_host": "vpn.example.com",
    "server_port": 443,
    "username": "your.account",
    "remember_password": true,
    "backend": "forti_ssl",
    "interface_hint": ""
  },
  "rules": [
    { "id": 1, "name": "RDP 範例", "enabled": true, "type": "port_forward",
      "listen_host": "127.0.0.1", "listen_port": 13389,
      "target_host": "192.0.2.10", "target_port": 3389 },
    { "id": 2, "name": "本地 SOCKS5", "enabled": true, "type": "socks5_proxy",
      "listen_host": "127.0.0.1", "listen_port": 1080 },
    { "id": 3, "name": "mstsc", "enabled": false, "type": "process_rule",
      "matcher": { "by": "exe_name", "value": "mstsc.exe" }, "action": "via_vpn" }
  ],
  "vpn_dns": null
}
```

## 安全性說明

- 密碼只存在記憶體；勾選「記住密碼」時交給系統憑證庫，不會寫入設定檔或 Log。
- 內建後端預設以系統信任鏈驗證伺服器憑證；填了指紋則只接受該憑證。
- 本地 SOCKS5 沒有認證，任何能連到監聽位址的程式都能使用你的 VPN 通道，請只監聽 `127.0.0.1`。
- 連續登入失敗可能讓 VPN 閘道暫時封鎖你的 IP，失敗後請先確認帳密再重試。

## 已知限制

- **內建 FortiGate 後端**：只支援帳號密碼登入；雙因子驗證（FortiToken／簡訊／Email）與 SAML 單一登入尚未支援。
  僅支援 PPP 通道模式與 TCP；伺服器公告的分割通道網段只會顯示在 Log，不會寫入路由表。

- **內網 DNS**：網域名稱由系統 DNS 解析（通常走 ISP），內網名稱可能解析失敗。`port_forward` 的目標請盡量填 **IP**。
  `vpn_dns` 欄位已預留，尚未實作。
- **Linux / macOS 路由**：這兩個系統選路只看目的位址，本工具除了綁定來源 IP，還會以 `SO_BINDTODEVICE`（Linux）／
  `IP_BOUND_IF`（macOS）把 Socket 綁到 VPN 介面。但搭配 `--no-routes` 時，VPN 介面上除了對端位址外沒有其他路由，
  目標網段若不可達，需自行在**該介面**加上專屬路由（不是預設路由），例如 `ip route add 192.0.2.0/24 dev ppp0`。
- **rasdial**：只能從命令列參數接收密碼，連線瞬間同機其他程序可看到參數。
- **SOCKS5**：不支援認證、UDP ASSOCIATE、BIND 與 IPv6 目標；請只監聽 `127.0.0.1`。
- 僅處理 IPv4 與 TCP。

## 授權

本專案以 [MIT 授權](LICENSE) 釋出。

內嵌的 Noto Sans TC 字型由 Google 以 SIL Open Font License 1.1 釋出，字型檔不包含在本儲存庫內；
散布內嵌了該字型的執行檔或安裝檔時，請一併遵守其授權條款。
