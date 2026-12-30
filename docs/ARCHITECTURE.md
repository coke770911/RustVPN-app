# RustVPN 架構文件

本文件說明 RustVPN 分流客戶端的設計目標、模組分工、執行緒模型與資料流，給要維護或擴充這個專案的人閱讀。
操作方式請看 [操作說明書](USER_GUIDE.md)。

## 1. 設計目標

| 目標 | 做法 |
| --- | --- |
| 連上 VPN 後，整台電腦的對外 IP 不變 | 任何後端都不修改系統 `0.0.0.0/0` 預設路由 |
| 只有指定的流量走 VPN | 流量必須先進入本工具的本地監聽埠（port forward／SOCKS5），再由本工具經 VPN 送出 |
| 單一原生執行檔 | eframe／egui 即時模式 GUI，字型內嵌，不需要 WebView |
| 密碼不落地 | 密碼只在記憶體，選擇記住時交給系統憑證庫 |
| 可擴充 | VPN 後端、對外出口、流量攔截各自以 Trait／列舉抽象 |

## 2. 整體架構

```mermaid
flowchart LR
    subgraph UI["主執行緒（eframe / egui）"]
        App["app.rs<br/>VpnApp"]
    end

    subgraph BG["背景執行緒（tokio Runtime）"]
        Ctl["runtime.rs<br/>controller 控制迴圈"]
        Backend["vpn_manager.rs<br/>VpnBackend"]
        Listeners["listener/<br/>port_forward · socks5"]
        Out["interface_proxy.rs<br/>Outbound"]
    end

    State[("state.rs<br/>Arc&lt;Mutex&lt;AppState&gt;&gt;")]
    Cfg[("config.json")]
    Keyring[("系統憑證庫")]

    App -- "UiCommand（mpsc）" --> Ctl
    Ctl --> Backend
    Ctl --> Listeners
    Listeners --> Out
    Backend -. "回傳" .-> Out
    Ctl -- "狀態／Log + request_repaint" --> State
    State -- "每幀讀取快照" --> App
    App <--> Cfg
    App <--> Keyring
```

### 執行緒模型

- **主執行緒**：`eframe::App::update` 負責繪製。它不做任何網路 I/O，也不等待背景工作。
- **背景執行緒**：`BackendHandle::spawn` 建立一條獨立執行緒，在其中建立 tokio 多執行緒 Runtime（2 個工作執行緒）並執行 `controller`。

兩邊的溝通只有兩條路：

| 方向 | 機制 | 說明 |
| --- | --- | --- |
| UI → 背景 | `tokio::sync::mpsc::UnboundedSender<UiCommand>` | `send` 不會阻塞，UI 不會卡住 |
| 背景 → UI | `Shared`（`Arc<Mutex<AppState>>`）＋ `egui::Context::request_repaint()` | 背景每次更新狀態或寫 Log 後要求重繪 |

`UiCommand` 有四種：`Connect`、`Disconnect`、`ApplyRules`、`Shutdown`。

### 控制迴圈（`runtime.rs`）

`controller` 是整個背景端唯一的狀態擁有者，持有目前的工作階段 `Active { backend, outbound, listeners }`。

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: Connect
    Connecting --> Connected: backend.connect 成功
    Connecting --> Failed: 後端回報錯誤
    Connecting --> Disconnected: Disconnect（取消）
    Connected --> Disconnected: Disconnect
    Connected --> Reconnecting: 健康檢查發現連線中斷（已啟用自動重連）
    Connected --> Failed: 健康檢查發現連線中斷（未啟用）
    Reconnecting --> Connected: 重連成功
    Reconnecting --> Failed: 重試 4 次失敗，或認證被拒
    Reconnecting --> Disconnected: Disconnect（取消）
    Failed --> Connecting: Connect
    Connected --> [*]: Shutdown
```

要點：

- **連線可取消**：`backend.connect()` 與「等待取消指令」放在同一個 `select!`。使用者在連線途中按「中斷連線」或關視窗，連線 Future 會被丟棄，接著呼叫 `backend.disconnect()` 清理。因此每個後端都必須在啟動子程序或工作後**立刻**把它存進 `self`。
- **健康檢查**：每 5 秒檢查一次 `backend.is_alive()`，以及（使用實體網卡時）該網卡是否仍存在。失敗就收掉所有監聽。
- **自動重連**：控制迴圈保留目前連線所用的 `ConnectRequest`（含密碼，只在記憶體）。健康檢查失敗且 `auto_reconnect` 開啟時進入 `reconnect()`：
  依 `RECONNECT_DELAYS`（3、10、30、60 秒）等待後呼叫與首次連線相同的 `establish()`，最多 4 次。
  `VpnError::is_retryable()` 為假的錯誤（`Auth`、`InvalidConfig`、`Unsupported`）立刻放棄，避免反覆送出被拒的帳密導致 IP 被封鎖。
  等待與連線都和「等待取消指令」放在同一個 `select!`，所以隨時可以取消。使用者主動中斷時會清掉保留的請求，不會重連。
- **收尾**：`teardown` 先停監聽（釋放 Socket），再呼叫後端的 `disconnect`。視窗關閉時 `on_exit` 會送 `Shutdown` 並 `join` 背景執行緒，確保不留下子程序。

## 3. 模組說明

| 模組 | 職責 |
| --- | --- |
| `main.rs` | 進入點、視窗設定、Release 版隱藏主控台 |
| `app.rs` | 介面、表單驗證、規則編輯、`setup_custom_fonts` |
| `runtime.rs` | 背景執行緒、`UiCommand`、控制迴圈 |
| `state.rs` | 共用狀態（連線狀態、Log、各規則的監聽狀態） |
| `config.rs` | `config.json` 的結構與讀寫 |
| `credentials.rs` | 以 `keyring` 存取系統憑證庫 |
| `vpn_manager.rs` | `VpnBackend` Trait 與「外部程式型」後端 |
| `fortissl/` | 內建 FortiGate SSL VPN 後端 |
| `interface_proxy.rs` | 網卡偵測、來源位址綁定、`Outbound` 出口抽象 |
| `listener/` | 流量轉發層 |
| `platform/` | 平台相依：隱藏主控台視窗、權限判斷、系統匣 |

### 3.1 VPN 後端（`VpnBackend`）

```rust
#[async_trait]
pub trait VpnBackend: Send {
    fn name(&self) -> &'static str;
    async fn connect(&mut self, request: &ConnectRequest, shared: &SharedHandle) -> Result<Outbound, VpnError>;
    async fn disconnect(&mut self, shared: &SharedHandle) -> Result<(), VpnError>;
    fn is_alive(&mut self) -> bool { true }
}
```

後端的唯一任務是「讓 VPN 可用，並回報一個對外出口（`Outbound`）」。

| 後端 | 平台 | 作法 | 回傳的出口 |
| --- | --- | --- | --- |
| `FortiSslBackend` | 全部 | 程式內建 FortiGate SSL VPN 用戶端 | `Outbound::Tunnel` |
| `DetectOnlyBackend` | 全部 | 不啟動任何程式，只找出已存在的 VPN 網卡 | `Outbound::Interface` |
| `RasdialBackend` | Windows | 呼叫 `rasdial` | `Outbound::Interface` |
| `OpenFortiVpnBackend` | macOS／Linux | 啟動 `openfortivpn --no-routes --no-dns`，密碼走標準輸入 | `Outbound::Interface` |
| `CustomCliBackend` | 全部 | 使用者自訂指令，密碼走環境變數／標準輸入 | `Outbound::Interface` |

平台專屬的後端以 `#[cfg(...)]` 包住，其他平台由 `make_backend` 回傳 `VpnError::Unsupported`，確保任何平台都能編譯。

### 3.2 對外出口（`Outbound`）

轉發層只認得 `Outbound`，不需要知道背後是哪一種 VPN：

```rust
pub enum Outbound {
    Interface(VpnInterface),   // 系統上的 VPN 虛擬網卡
    Tunnel(NetstackHandle),    // 內建通道（使用者空間網路堆疊）
}
// outbound.connect(dest) -> OutboundStream
// stream.relay(inbound)  -> 與本機進來的連線雙向轉發
```

**`Outbound::Interface`：綁定來源位址**

用 `socket2` 建立 Socket，在 `connect()` 之前 `bind()` 到 VPN 網卡的 IPv4，並啟用 `TCP_NODELAY`。

| 平台 | 額外處理 | 原因 |
| --- | --- | --- |
| Windows | 無 | 綁定來源 IP 後，系統會從擁有該 IP 的介面送出 |
| Linux | `SO_BINDTODEVICE` | 選路只看目的位址，必須指定介面 |
| macOS | `IP_BOUND_IF` | 同上，以介面索引指定 |

**`Outbound::Tunnel`：使用者空間網路堆疊**

見下一節。

### 3.3 內建 FortiGate SSL VPN（`fortissl/`）

這個後端不建立虛擬網卡，所以不需要系統管理員權限，系統路由表與 DNS 完全不受影響。

```mermaid
sequenceDiagram
    participant B as FortiSslBackend
    participant G as FortiGate
    participant T as 通道工作（mod.rs）
    participant N as 網路堆疊（netstack.rs）

    B->>G: POST /remote/logincheck（帳號、密碼、Realm）
    G-->>B: Set-Cookie: SVPNCOOKIE
    B->>G: GET /remote/fortisslvpn_xml（僅供顯示）
    B->>G: 新 TLS 連線：GET /remote/sslvpn-tunnel
    Note over B,G: 之後這條連線只傳 PPP 框架
    T->>G: LCP Configure-Request
    G-->>T: LCP 協商完成
    T->>G: IPCP Configure-Request（位址 0.0.0.0）
    G-->>T: IPCP Nak／Ack（分配內網位址與 DNS）
    T-->>B: Up（ip, dns）
    B->>N: 建立網路堆疊
    loop 連線期間
        N->>T: IP 封包
        T->>G: PPP 框架
        G-->>T: PPP 框架
        T-->>N: IP 封包
    end
```

| 檔案 | 內容 |
| --- | --- |
| `http.rs` | 解析閘道名稱並逐一嘗試位址（IPv4 優先、各有時限）、TLS 連線（`native-tls`，使用系統信任鏈）、憑證指紋驗證、極簡 HTTP/1.1 用戶端、登入與登出 |
| `ppp.rs` | 通道框架與 PPP 狀態機。純邏輯、不做 I/O：`handle(封包) -> Vec<PppEvent>` |
| `netstack.rs` | 以 `smoltcp` 實作的使用者空間 TCP/IP 堆疊，提供 `NetstackHandle::connect` |
| `mod.rs` | 後端本體與通道主迴圈：驅動 PPP、保活、在 TLS 與網路堆疊之間搬運封包 |

**通道框架**：每個 PPP 封包前加 6 位元組標頭 `[總長度 u16][0x50 0x50][PPP 長度 u16]`（大端序，總長度 = PPP 長度 + 6）。PPP 封包從協定欄位開始，沒有 HDLC 的 `FF 03` 與 FCS。

**PPP 協商策略**：LCP 只接受 MRU、Async-Map、Magic-Number，其餘選項（認證、欄位壓縮）一律回絕，因為認證已在 HTTPS 階段完成；IPCP 送出位址 `0.0.0.0`，由伺服器以 Nak 告知分配的位址。不支援的協定（IPv6CP、CCP）以 LCP Protocol-Reject 回絕。

**保活與延遲**：每 5 秒送 LCP Echo-Request；30 秒內沒有收到任何封包就判定通道中斷。
Echo-Request 的 Identifier 與送出時間會被記下，收到對應的 Echo-Reply 時算出來回延遲並寫入共用狀態（狀態列顯示）。
`LatencyJudge` 負責判斷：延遲連續 3 次超過 `latency_limit_ms` 就結束通道（原因會寫入 Log），再由健康檢查與自動重連接手；上限為 0 時不判斷。
逾時未回覆的 Echo 以「已等待的時間」計入。注意 Echo-Reply 與資料共用同一條 TLS 連線，大量傳輸時量到的延遲會偏高。

**網路堆疊的結構**：一個工作獨占 smoltcp 的 `Interface` 與 `SocketSet`。轉發層呼叫 `connect` 取得 `VirtualStream`，雙方用有界通道交換位元組，並以 `Notify` 互相喚醒。

- 背壓：通道滿了，堆疊就不從 Socket 取資料，TCP 接收視窗自然縮小；反方向同理。
- 關閉：轉發層丟棄送端 → 堆疊對遠端送 FIN；遠端送完 → 堆疊丟棄送端，轉發層讀到 EOF。
- 放棄：兩端通道都關閉時重設連線，並多留一輪讓 RST 送出。
- 封包佇列塞滿時直接丟棄封包，交給 TCP 重傳。

**憑證驗證**：預設用系統信任鏈。驗證失敗時另外取得該憑證的 SHA-256 指紋附在錯誤訊息；使用者核對後填入設定，之後只接受指紋完全相同的憑證。

### 3.4 流量轉發層（`listener/`）

| 階段 | 類型 | 狀態 | 說明 |
| --- | --- | --- | --- |
| 一 | `port_forward` | 已實作 | 本地埠 → 固定目標 |
| 二 | `socks5_proxy` | 已實作 | RFC 1928：無認證、`CONNECT`、IPv4／網域名稱 |
| 三 | `process_rule` | 預留 | `ProcessInterceptor` Trait，預設實作回報未支援 |

`ListenerSet` 管理所有監聽工作。每個監聽工作擁有自己的 `JoinSet`（進行中的連線），工作被中止時連線一併關閉，Socket 立即釋放。單一規則綁定失敗（例如埠被占用）不影響其他規則。

**擴充 `process_rule`**：新增一個實作 `ProcessInterceptor` 的型別（例如接 WinDivert），讓 `listener/process.rs` 的 `default_interceptor()` 回傳它即可。這類機制通常需要系統管理員權限，`build.rs` 已預留 UAC Manifest（`--features uac-manifest`）。

### 3.5 設定與憑證

- `config.json` 位於系統設定目錄下的 `RustVPN/`（Windows 為 `%APPDATA%\RustVPN\`）。
- 所有結構都有 `#[serde(default)]`，新增欄位不會讓舊設定檔讀取失敗。
- 設定檔有 `version` 欄位；`AppConfig::migrate()` 在載入時把舊版升級（版本 2：補上缺少的 SSH／HTTP／HTTPS 範例規則；版本 3：補上 WinRM；版本 4：補上 FTP；版本 5：補上 SQL Server 與 PostgreSQL；版本 6：補上 MySQL；版本 7：把預設規則名稱結尾的「範例」拿掉，只改名稱與舊版預設值完全相同的規則）。每個範例只在跨過它的版本時補一次，使用者刪掉後不會再長回來。
- 規則表格只提供啟用、編輯、刪除與流量顯示；程式不啟動任何外部用戶端（遠端桌面、SSH、瀏覽器），由使用者自行連到本地監聽位址。
- 規則以 `type` 欄位區分種類（`port_forward`／`socks5_proxy`／`process_rule`）。
- `vpn_dns` 欄位已預留，尚未使用。
- 密碼的憑證庫鍵值為服務 `RustVPN`、帳戶 `<帳號>@<伺服器>`。

### 3.6 字型

`build.rs` 檢查 `assets/fonts/NotoSansTC-Regular.ttf` 是否存在：

- 存在：設定 `cfg(embedded_font)`，`app.rs` 以 `include_bytes!` 內嵌。
- 不存在：仍可編譯，執行時依序嘗試各平台常見的系統中文字型。

字型同時加到 `Proportional` 與 `Monospace` 字族的最後（Fallback），英數沿用 egui 內建字型。必須使用 Static 版本，Variable Font 在 egui 會渲染異常。

### 3.7 系統匣（`platform/tray.rs`，僅 Windows）

視窗最小化時，`update()` 偵測到 `viewport().minimized` 就呼叫 Win32 `ShowWindow(SW_HIDE)` 把視窗隱藏，只留系統匣圖示（`tray-icon` crate）。
背景執行緒與 UI 無關，所以 VPN 與轉發不受影響。

視窗隱藏後 eframe 不保證繼續呼叫 `update()`，因此還原不能靠 `ViewportCommand`：
系統匣的事件處理函式直接呼叫 `ShowWindow(SW_RESTORE)`，再 `request_repaint()` 讓畫面迴圈恢復。
選單的「中斷連線」透過 `BackendHandle::sender()` 取得的另一個送端直接送 `UiCommand::Disconnect`；
「結束」則先還原視窗再送 `ViewportCommand::Close`，由 `on_exit` 統一收尾。

其他平台 `Tray::new` 回傳 `None`，最小化維持系統預設行為。品牌圖示（藍底、白色盾牌、盾牌內的分流線）只在 `scripts/make-icon.py` 定義，產出的圖檔放在 `assets/icon/` 並納入版控：視窗與系統匣以 `include_bytes!` 內嵌 PNG，Windows 執行檔由 `build.rs`（`winresource`）嵌入 `.ico`，安裝檔、macOS 的 `.icns` 與 Linux 的選單圖示也取自同一組圖檔。

#### 單一執行個體（`platform/single_instance.rs`，僅 Windows）

`main()` 在建立視窗之前先呼叫 `single_instance::acquire()`，以 `CreateMutexW` 建立具名 Mutex（`Local\` 命名空間，同一個登入工作階段內互斥）。
Mutex 已存在表示另一份正在執行（包含縮在系統匣）：這時用 `FindWindowW` 以視窗標題找出原本的主視窗，
呼叫 `ShowWindow(SW_RESTORE)` 與 `SetForegroundWindow` 把它叫回前景，新的一份直接結束，不建立視窗也不啟動背景執行緒。
視窗標題是 `main.rs` 的 `WINDOW_TITLE` 常數，建立視窗與尋找視窗共用同一個值。
原本那一份可能還在啟動中，所以找不到視窗時會重試（最多約 2 秒）。
macOS 的 `.app` 由系統保證只開一份；Linux 尚未處理，`acquire()` 一律回傳 `true`。

### 3.8 FTP 轉發（`listener/ftp.rs`）

目標埠為 21 的 `port_forward` 規則由 `ftp::run` 處理，其餘仍是單純的位元組轉發。
FTP 被動模式下，伺服器會在控制連線的回覆裡告訴用戶端資料連線要連到哪個位址與埠；
單純轉發時用戶端會直接去連那個內網位址，連不到也不經過 VPN。所以這個模組逐行讀控制連線：

- 伺服器回覆 `227`（PASV）或 `229`（EPSV）時，在本機開一個臨時監聽埠並把回覆改寫成本機位址；
  連進來的資料連線經 `Outbound` 轉到「控制連線的目標主機」的該埠。伺服器回覆裡的位址一律不採用，
  避免被引導去連別的主機。臨時埠只接受來自同一個用戶端位址的一條連線，60 秒沒人連就關閉。
- 用戶端送出 `PORT`／`EPRT`（主動模式）時直接回覆 502，不送往伺服器。
- 用戶端送出 `AUTH` 且伺服器回覆 `234` 後，連線已加密，之後改為單純轉發並在 Log 提示。

`OutboundStream` 只提供整條轉發（`relay`）。為了逐行讀寫又不讓轉發層依賴出口的種類，
控制連線透過一對 loopback 連線轉接（`bridge`）。每條控制連線衍生的工作都放在同一個 `JoinSet`，
控制連線結束或監聽被中止時一併結束。協定解析是純函式（`parse_passive`、`rewrite_passive`、`classify_command`），可單獨測試。

### 3.9 流量統計（`state::Traffic`）

每條規則有一個 `Traffic`（兩個 `AtomicU64`：上傳與下載位元組數），存在 `AppState::traffic`。
`ListenerSet::start` 以 `Shared::traffic_for(rule.id)` 取得計數器並交給監聽工作；
`OutboundStream::relay` 在每次寫出資料後累加，所以實體網卡與內建通道兩種出口都會計入，FTP 的控制連線與資料連線也是。

- 轉發工作只做原子加法，不需要取得狀態鎖；UI 每一幀以 `traffic_snapshot()` 讀取，連線中每秒要求重繪一次。
- 計數器以規則 id 為鍵並在重新連線時沿用，所以斷線重連不會歸零；`reset_traffic()` 只把數值清為 0，進行中的連線繼續累計。
- 目前只存在記憶體，關閉程式即消失。

## 4. 一條連線的完整路徑

以 RDP 為例（內建後端）：

```mermaid
flowchart LR
    A["mstsc.exe"] -- "TCP 127.0.0.1:13389" --> B["port_forward<br/>監聽工作"]
    B -- "Outbound.connect(目標:3389)" --> C["NetstackHandle"]
    C -- "IP 封包" --> D["通道工作<br/>PPP 框架"]
    D -- "TLS 443<br/>（走 ISP 預設路由）" --> E["FortiGate"]
    E --> F["內網 RDP 主機"]
```

電腦上的其他程式不會經過本地監聽埠，所以完全不受影響。

## 5. 錯誤處理與安全性

- 後端錯誤統一為 `VpnError`（`thiserror`），顯示給使用者的是中文訊息。
- 登入失敗不區分「帳號不存在」與「密碼錯誤」。
- Log 不會出現密碼。登入失敗時只顯示伺服器回應中的代碼（`ret=`、`err=`）或本文開頭。
- 自訂 CLI 的密碼放在子程序的環境變數 `RUSTVPN_PASSWORD`，不出現在命令列；`rasdial` 是例外，它只能從命令列參數接收密碼。
- Windows 上呼叫外部程式一律加 `CREATE_NO_WINDOW`，避免閃出主控台視窗。
- 本地 SOCKS5 沒有認證，應只監聽 `127.0.0.1`。

## 6. 測試

```powershell
cargo test
```

| 範圍 | 測試內容 |
| --- | --- |
| `fortissl::ppp` | 框架編解碼；模擬 FortiGate 的 LCP／IPCP 協商直到取得位址；Echo 回覆與 Protocol-Reject |
| `listener::ftp` | 被動模式回覆的解析與改寫；以假的 FTP 伺服器驗證 PASV／EPSV 資料連線確實經過轉發層、主動模式被拒絕 |
| `fortissl`（`LatencyJudge`） | 連續超過上限才判定異常；上限為 0 時不判斷 |
| `fortissl::http` | 表單編碼、Cookie 擷取、指紋解析、chunked 解碼、設定 XML 解析、登入回應摘要 |
| `fortissl::netstack` | 以另一個 smoltcp 介面當對端，1 MB 資料來回一致並正常關閉；連線被拒 |
| `listener` | port forward 雙向轉發與埠釋放；SOCKS5 的 IPv4／網域名稱目標與不支援的指令 |

另有一個預設略過的唯讀檢查（不送帳密），用來確認對真實閘道的 TLS 與 HTTP 解析：

```powershell
$env:RUSTVPN_TEST_HOST = "vpn.example.com"; cargo test -- --ignored live_gateway
```

## 7. 已知限制與後續方向

| 項目 | 現況 | 可能的做法 |
| --- | --- | --- |
| 內網 DNS | 網域名稱由系統 DNS 解析 | 在網路堆疊加 UDP，向伺服器提供的 DNS 查詢（`vpn_dns` 已預留） |
| 雙因子／SAML 登入 | 不支援 | 在 `http::login` 處理 `tokeninfo` 挑戰；SAML 需要內嵌瀏覽器 |
| UDP 轉發 | 不支援 | SOCKS5 UDP ASSOCIATE ＋ smoltcp UDP socket |
| 依應用程式自動分流 | 僅預留介面 | 實作 `ProcessInterceptor` |
| IPv6 | 不支援 | — |
