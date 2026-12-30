# 把操作說明書（docs/USER_GUIDE.md）轉成 PDF：dist/RustVPN-UserGuide-<版本>.pdf
# 用法（在專案根目錄）： pwsh -File scripts/build-user-guide-pdf.ps1
#
# 需求：PowerShell 7（內建 ConvertFrom-Markdown），以及 Microsoft Edge 或 Google Chrome（用無頭模式列印成 PDF）。
# 有 assets/fonts/NotoSansTC-Regular.ttf 時會內嵌該字型，任何電腦開啟都能正確顯示中文；
# 沒有時改用系統的中文字型。另有 assets/fonts/NotoSansTC-Bold.ttf 時粗體字用真正的粗體字重
# （scripts/fetch-font.ps1 -Bold 會下載），沒有時由一般字重加粗模擬。
#
# 第一頁標題上方會放品牌圖示 assets/icon/rustvpn.svg。
#
# 檔名使用英數字：GitHub Release 的附件檔名不支援中文。
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# 1. 版本號與儲存庫網址取自 Cargo.toml
$cargo = Get-Content Cargo.toml
$versionLine = $cargo | Where-Object { $_ -match '^version\s*=\s*"(.+)"' } | Select-Object -First 1
if (-not $versionLine) { throw '無法從 Cargo.toml 讀取版本號' }
$version = [regex]::Match($versionLine, '"(.+)"').Groups[1].Value
$repoLine = $cargo | Where-Object { $_ -match '^repository\s*=\s*"(.+)"' } | Select-Object -First 1
$repo = if ($repoLine) { [regex]::Match($repoLine, '"(.+)"').Groups[1].Value.TrimEnd('/') } else { '' }

# 2. 找瀏覽器
$browsers = @(@(
    "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Google\Chrome\Application\chrome.exe",
    "${env:ProgramFiles(x86)}\Google\Chrome\Application\chrome.exe"
) | Where-Object { $_ -and (Test-Path $_) })
if (-not $browsers) { throw '找不到 Microsoft Edge 或 Google Chrome，無法產生 PDF' }
$browser = $browsers[0]

# 3. Markdown → HTML
$body = (Get-Content -Raw -Encoding utf8 'docs/USER_GUIDE.md' | ConvertFrom-Markdown).Html

# 標題加上與 GitHub 相同規則的錨點，讓目錄的連結在 PDF 裡可以跳轉。
$body = [regex]::Replace($body, '<h([1-6])(?: id="[^"]*")?>(.*?)</h\1>', {
        param($match)
        $text = [regex]::Replace($match.Groups[2].Value, '<[^>]+>', '')
        $text = [System.Net.WebUtility]::HtmlDecode($text)
        $slug = [regex]::Replace($text.ToLowerInvariant(), '[^\p{L}\p{N}\- _]', '').Replace(' ', '-')
        '<h{0} id="{1}">{2}</h{0}>' -f $match.Groups[1].Value, $slug, $match.Groups[2].Value
    })

# 相對連結（指向儲存庫裡的其他檔案）在 PDF 裡會失效，改成 GitHub 上的網址。
if ($repo) {
    $body = [regex]::Replace($body, 'href="(?!https?:|mailto:|#)([^"]+)"', {
            param($match)
            $target = $match.Groups[1].Value
            $path = if ($target.StartsWith('../')) { $target.Substring(3) } else { "docs/$target" }
            'href="{0}/blob/main/{1}"' -f $repo, $path
        })
}

$fontPath = Join-Path $root 'assets/fonts/NotoSansTC-Regular.ttf'
$boldPath = Join-Path $root 'assets/fonts/NotoSansTC-Bold.ttf'
$fontFace = ''
if (Test-Path $fontPath) {
    $fontUri = ([System.Uri](Resolve-Path $fontPath).Path).AbsoluteUri
    $fontFace = "@font-face { font-family: 'Guide Sans'; font-weight: 400; src: url('$fontUri'); }"
    if (Test-Path $boldPath) {
        $boldUri = ([System.Uri](Resolve-Path $boldPath).Path).AbsoluteUri
        $fontFace += "`n@font-face { font-family: 'Guide Sans'; font-weight: 700; src: url('$boldUri'); }"
    } else {
        Write-Warning '未找到 assets/fonts/NotoSansTC-Bold.ttf，PDF 的粗體字由一般字重加粗模擬（執行 scripts/fetch-font.ps1 -Bold 可下載）。'
    }
} else {
    Write-Warning '未找到 assets/fonts/NotoSansTC-Regular.ttf，PDF 改用系統的中文字型。'
}

# 品牌圖示放在第一頁標題上方；用向量版，放大列印也不會模糊。
$iconPath = Join-Path $root 'assets/icon/rustvpn.svg'
$iconTag = ''
if (Test-Path $iconPath) {
    $iconUri = ([System.Uri](Resolve-Path $iconPath).Path).AbsoluteUri
    $iconTag = "<img class=`"brand-icon`" src=`"$iconUri`" alt=`"RustVPN 圖示`">"
} else {
    Write-Warning '未找到 assets/icon/rustvpn.svg，PDF 不會有品牌圖示。'
}

$html = @"
<!DOCTYPE html>
<html lang="zh-Hant">
<head>
<meta charset="utf-8">
<title>RustVPN 操作說明書 $version</title>
<style>
$fontFace
@page { size: A4; margin: 18mm 16mm; }
body { font-family: 'Guide Sans', 'Microsoft JhengHei', 'PingFang TC', 'Noto Sans CJK TC', sans-serif;
       font-size: 10.5pt; line-height: 1.65; color: #1f2328; }
h1 { font-size: 22pt; border-bottom: 2px solid #1f2328; padding-bottom: 6px; }
h2 { font-size: 15pt; border-bottom: 1px solid #d0d7de; padding-bottom: 4px; margin-top: 28px; }
h3 { font-size: 12pt; margin-top: 20px; }
h1, h2, h3 { break-after: avoid; }
table { border-collapse: collapse; width: 100%; margin: 10px 0; break-inside: avoid; }
th, td { border: 1px solid #d0d7de; padding: 5px 8px; text-align: left; vertical-align: top; }
th { background: #f6f8fa; }
code { font-family: Consolas, 'Cascadia Mono', 'Guide Sans', monospace; font-size: 9.5pt;
       background: #f6f8fa; padding: 1px 4px; border-radius: 3px; }
pre { background: #f6f8fa; padding: 10px 12px; border-radius: 4px; white-space: pre-wrap;
      word-break: break-all; break-inside: avoid; }
pre code { background: none; padding: 0; }
a { color: #0969da; text-decoration: none; }
.brand { display: flex; align-items: center; gap: 12px; margin-bottom: 4px; }
.brand-icon { width: 18mm; height: 18mm; }
.version { color: #57606a; font-size: 9.5pt; margin: 0; }
</style>
</head>
<body>
<div class="brand">
$iconTag
<p class="version">版本 $version</p>
</div>
$body
</body>
</html>
"@

# 4. HTML → PDF（瀏覽器無頭模式）
New-Item -ItemType Directory -Force dist | Out-Null
$work = Join-Path ([System.IO.Path]::GetTempPath()) "rustvpn-guide-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
try {
    $htmlFile = Join-Path $work 'guide.html'
    [System.IO.File]::WriteAllText($htmlFile, $html, [System.Text.UTF8Encoding]::new($false))
    $pdf = Join-Path $root "dist\RustVPN-UserGuide-$version.pdf"
    if (Test-Path $pdf) { Remove-Item $pdf }

    $arguments = @(
        '--headless', '--disable-gpu', '--no-first-run', '--no-pdf-header-footer',
        "--user-data-dir=`"$(Join-Path $work 'profile')`"",
        "--print-to-pdf=`"$pdf`"",
        ([System.Uri]$htmlFile).AbsoluteUri
    )
    $process = Start-Process -FilePath $browser -ArgumentList $arguments -Wait -PassThru -WindowStyle Hidden
    if (-not (Test-Path $pdf)) {
        throw "瀏覽器沒有產生 PDF（結束代碼 $($process.ExitCode)）"
    }
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}

$file = Get-Item $pdf
Write-Host ("已產生：{0}（{1:N0} KB）" -f $file.FullName, ($file.Length / 1KB))
