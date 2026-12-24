# 字型放置說明

請把 **Static（靜態）** 版本的 `NotoSansTC-Regular.ttf` 放在這個目錄：

```
assets/fonts/NotoSansTC-Regular.ttf
```

- 來源：<https://fonts.google.com/noto/specimen/Noto+Sans+TC> →「Get font」→「Download all」，
  解壓縮後取 `static/NotoSansTC-Regular.ttf`。
- **不要**使用壓縮檔根目錄的 `NotoSansTC-VariableFont_wght.ttf`（可變字型），`egui` 渲染會異常。
- 也可以在專案根目錄執行 `pwsh -File scripts/fetch-font.ps1` 自動下載。

- 選用：`NotoSansTC-Bold.ttf`（同樣取 Static 版，或執行 `pwsh -File scripts/fetch-font.ps1 -Bold`）。
  只有產生操作說明書 PDF 時用來顯示粗體字，不會內嵌進執行檔。

放好之後重新 `cargo build`，`build.rs` 會偵測到檔案並以 `include_bytes!` 內嵌進執行檔。
沒有這個檔案也能編譯，但執行時會改用系統字型（Windows 微軟正黑體、macOS 蘋方、Linux Noto CJK）。
