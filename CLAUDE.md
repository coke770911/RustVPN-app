# RustVPN 專案代理規則

本檔是這個專案專用的規則，與全域規則衝突時以本檔為準。
背景知識請先讀 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)，規劃與待辦請讀 [docs/PLAN.md](docs/PLAN.md)。

## 語言與文件

- 所有給使用者看的文字用繁體中文：回覆、介面字串、Log 訊息、錯誤訊息、程式註解、commit 訊息、文件。
- 程式碼識別字、指令、檔名、協定名稱保留原文。
- 功能有變更時，同一次修改要一併更新 `README.md`、`docs/USER_GUIDE.md`（使用者看得到的行為）、
  `docs/ARCHITECTURE.md`（設計或模組有變）與 `docs/PLAN.md`（完成或新增的項目）。

## 機密與範例資料（最重要）

任何會進版控、Release、Log 範例或文件的內容，**都不可以出現真實環境的資訊**：

- 不寫真實的 VPN 伺服器名稱、帳號、密碼、Token、憑證指紋、內外網 IP、學校或公司名稱、個人 Email。
- 範例一律使用保留給文件的值：
  - 主機名稱：`vpn.example.com`、`example.com`
  - IPv4：`192.0.2.0/24`、`198.51.100.0/24`、`203.0.113.0/24`（RFC 5737），以及 `127.0.0.1`、`0.0.0.0`
  - 帳號：`your.account`
- 不要把使用者貼來的截圖、Log、設定檔內容原樣寫進任何檔案；需要引用時先把主機、帳號、IP 換成上面的範例值。
- 對真實閘道的測試只能透過環境變數指定（`RUSTVPN_TEST_HOST`），不可把主機名稱寫死在程式或文件裡。
- 提交前執行下面的掃描，結果必須是空的（只允許上列保留位址）：

```powershell
git grep -nIE "\b(10|172\.(1[6-9]|2[0-9]|3[01])|192\.168)\.[0-9]+\.[0-9]+\b" -- . ":!Cargo.lock"
```

- Git 提交使用 GitHub 的 noreply 位址（已設定在這個儲存庫的 local config），不要改回個人 Email。
- `assets/fonts/*.ttf`、`dist/`、`target/`、`config.json`、`.env` 不進版控。

## 不可違反的設計原則

1. **不修改系統預設路由**。任何後端都不能改寫 `0.0.0.0/0` 路由或系統 DNS；整台電腦的對外 IP 必須維持不變。
2. **密碼不落地**。密碼只在記憶體；要保存時只能交給 `credentials.rs`（系統憑證庫）。
   不可寫入 `config.json`、Log、錯誤訊息、命令列參數（`rasdial` 是已記載的例外）。
3. **認證失敗不重試**。自動重連只重試網路層的失敗；`VpnError::Auth`、`InvalidConfig`、`Unsupported` 一律立刻放棄，
   因為反覆送出被拒的帳密會讓伺服器封鎖使用者的 IP。新增錯誤類型時要決定它是否 `is_retryable()`。
4. **UI 執行緒不做 I/O**。`app.rs` 只送 `UiCommand`、讀 `Shared` 的快照；網路與子程序一律在 tokio 背景執行緒。
   持有 `Shared::lock()` 的期間不可再呼叫 `Shared` 的其他方法（會死結）。
5. **可取消、可收尾**。後端在啟動子程序或工作後要立刻存進 `self`，讓 `disconnect()` 清得到；
   `disconnect()` 必須可以重複呼叫。視窗關閉時不可留下子程序或佔用中的 Socket。
6. **任何平台都要能編譯**。平台專屬程式碼用 `#[cfg(...)]` 包住，並為其他平台提供回傳友善錯誤的版本。
   Windows 上呼叫外部程式一律使用 `platform::std_command`／`platform::tokio_command`（含 `CREATE_NO_WINDOW`）。
7. **轉發層只認 `Outbound`**。`listener/` 不可以直接依賴某一種後端或網卡；新增出口型態時擴充 `Outbound` 列舉。
8. **登入失敗訊息不區分帳號或密碼錯誤**，也不直接顯示伺服器回應全文，只顯示 `summarize_login_reply` 整理過的代碼。

## 程式風格

- 強型別：變數、參數、回傳值明確標註型別；不使用 `unwrap()`／`expect()` 處理執行期可能發生的錯誤（測試除外）。
- 錯誤用 `VpnError`（`thiserror`）或 `io::Error`，訊息用繁體中文，要讓使用者看得懂下一步該做什麼。
- 修改 `.github/workflows/` 時：權限維持最小（預設 `contents: read`），機密只能放在儲存庫的 Secrets，不可寫進流程檔。
- `unsafe` 區塊必須附 `// SAFETY：` 說明。
- 表單送出只走單一函式（例如 `submit_connect`），開頭先檢查忙碌狀態以防重複送出；Enter 與按鈕共用同一個旗標。
- 純邏輯與 I/O 分開（參考 `fortissl/ppp.rs`），讓協定邏輯可以不靠網路測試。

## 建置、測試與驗證

```powershell
cargo fmt
```

```powershell
cargo build
```

```powershell
cargo test
```

- 修改後必須 `cargo fmt`、編譯零警告、`cargo test` 全過才算完成。CI（`.github/workflows/ci.yml`）會在三個平台以 `-D warnings` 再檢查一次。
- 新增協定處理或狀態機邏輯時要附測試；碰到網路堆疊（`netstack.rs`）要跑過端對端測試。
- 沒辦法自動驗證的部分（真實 VPN 登入、系統匣點擊、實際斷線重連）要在回報時明講「未驗證」，不可當成已完成。
- 不要用使用者的帳號密碼自行測試登入；需要實測時請使用者操作並回報 Log。
- 對真實閘道的任何請求都要節制：不可連續送出登入請求，失敗後不自動重試。

## 版本、提交與發布

- 版本格式 `x.y.z`，規則同全域設定（`z` 滿 20 進位）。**每次 push 前遞增一次**，同步更新三處：
  `Cargo.toml`、`Cargo.lock`（執行 `cargo check` 即會更新）、`README.md` 的「目前版本」。
- push 前依序：更新版本號 → 更新文件 → 執行機密掃描 → 提交 → push。
- 沒有被要求時不要 commit、push 或建立 Release。
- 發布安裝檔由 GitHub Actions 進行：版本號推送到 `main` 後，推送標籤 `v<版本>`，
  `.github/workflows/release.yml` 會測試、打包 Windows 安裝檔、Linux 的 `.deb`／`.tar.gz` 與 macOS 的 `.app`、把操作說明書轉成 PDF（`scripts/build-user-guide-pdf.ps1`）並建立 Release。推送標籤等同發布，同樣要先得到使用者同意。
- 推送後到 Actions 確認 CI 通過；失敗時要回報並修正，不可當成已完成。
- 需要在本機打包時（例如測試安裝檔）：

```powershell
pwsh -File scripts/build-installer.ps1
```

  產出 `dist/RustVPN-Setup-<版本>.exe`。Release 標籤為 `v<版本>`，說明要包含 SHA-256、已知限制，以及「安裝檔沒有數位簽章」的提醒。
- 建置安裝檔或 release 執行檔前，要先確認沒有執行中的 `rustvpn-app.exe`（會鎖住檔案）；
  只能關閉自己啟動的程序，使用者正在用的視窗要先徵得同意。

## 目錄速查

| 路徑 | 內容 |
| --- | --- |
| `src/app.rs` | egui 介面 |
| `src/runtime.rs` | 背景控制迴圈、自動重連 |
| `src/vpn_manager.rs` | `VpnBackend` Trait、外部程式型後端 |
| `src/fortissl/` | 內建 FortiGate SSL VPN（HTTP 登入、PPP、使用者空間網路堆疊） |
| `src/interface_proxy.rs` | 網卡偵測、`Outbound` |
| `src/listener/` | port forward、SOCKS5、`ProcessInterceptor` |
| `src/platform/` | 平台相依：RDP、權限、系統匣 |
| `installer/`、`scripts/` | 安裝檔腳本、建置與字型下載腳本 |
| `.github/workflows/` | GitHub Actions：CI 與發布流程 |
| `docs/` | 操作說明書、架構文件、規劃文件 |
