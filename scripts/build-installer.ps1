# 建置 Windows 安裝檔：dist/RustVPN-Setup-<版本>.exe
# 用法（在專案根目錄）： pwsh -File scripts/build-installer.ps1
#
# 需求：Rust 工具鏈、Inno Setup 6（winget install JRSoftware.InnoSetup）。
# 版本號取自 Cargo.toml，不需要另外維護。
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# 1. 找出 Inno Setup 編譯器
# 外層再包一次 @()：只找到一個路徑時，PowerShell 會把結果還原成單一字串，[0] 會變成取第一個字元。
$candidates = @(@(
    (Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) })
if (-not $candidates) {
    throw '找不到 Inno Setup（ISCC.exe）。請先執行：winget install JRSoftware.InnoSetup'
}
$iscc = $candidates[0]

# 2. 從 Cargo.toml 讀版本號
$versionLine = Get-Content Cargo.toml | Where-Object { $_ -match '^version\s*=\s*"(.+)"' } | Select-Object -First 1
if (-not $versionLine) { throw '無法從 Cargo.toml 讀取版本號' }
$version = [regex]::Match($versionLine, '"(.+)"').Groups[1].Value

# 3. 字型：沒有內嵌字型的安裝檔在別台電腦上可能顯示異常，先提醒
if (-not (Test-Path 'assets/fonts/NotoSansTC-Regular.ttf')) {
    Write-Warning '未找到 assets/fonts/NotoSansTC-Regular.ttf，執行檔將不內嵌字型（執行時改用系統字型）。'
}

# 4. 建置 release 執行檔（.cargo/config.toml 已設定靜態連結 C 執行階段，不需另裝 VC++ 可轉散發套件）
cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'cargo build 失敗' }

# 5. 打包
& $iscc "/DAppVersion=$version" /Qp 'installer\rustvpn.iss'
if ($LASTEXITCODE -ne 0) { throw 'Inno Setup 編譯失敗' }

$setup = Get-Item "dist\RustVPN-Setup-$version.exe"
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash
Write-Host ("已產生：{0}（{1:N1} MB）" -f $setup.FullName, ($setup.Length / 1MB))
Write-Host "SHA-256：$hash"
