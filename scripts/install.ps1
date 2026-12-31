<#
.SYNOPSIS
  nexus-mcp Windows 通用一键安装脚本（支持服务端优先与 GitHub Releases 自动回退，强制 SHA-256 校验）
.EXAMPLE
  & ([scriptblock]::Create((irm 'https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install.ps1'))) -Mode node -Source github -Server 'https://hub.example.com' -Pair 'ABCD-EFGH'
#>
param(
  [ValidateSet('node', 'headless', 'auto')]
  [string]$Mode = 'node',
  [ValidateSet('auto', 'server', 'github')]
  [string]$Source = 'auto',
  [string]$Server = '',
  [string]$Pair = '',
  [string]$Ticket = '',
  [switch]$Knock,
  [string]$Version = 'latest',
  [string]$Repo = 'eggacheb/nexus-mcp',
  [string]$InstallDir = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

try {
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

# 严格参数白名单校验（防命令与参数注入）
if ($Repo -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') {
  throw "非法的 GitHub 仓库参数: $Repo"
}

$CleanServer = $Server.Trim().TrimEnd('/')
if (-not [string]::IsNullOrEmpty($CleanServer)) {
  if ($CleanServer -match '[\s''"`$]') {
    throw 'Server 地址包含非法字符'
  }
  $parsedUri = $null
  if (-not [Uri]::TryCreate($CleanServer, [UriKind]::Absolute, [ref]$parsedUri)) {
    throw "非法的 Server URL: $CleanServer"
  }
  if ($parsedUri.Scheme -ne 'http' -and $parsedUri.Scheme -ne 'https') {
    throw 'Server URL 仅允许 http 或 https 协议'
  }
  if (-not [string]::IsNullOrEmpty($parsedUri.UserInfo) -or -not [string]::IsNullOrEmpty($parsedUri.Query) -or -not [string]::IsNullOrEmpty($parsedUri.Fragment)) {
    throw 'Server URL 不允许包含凭据、查询串或片段'
  }
}

$CleanPair = $Pair.Trim()
if (-not [string]::IsNullOrEmpty($CleanPair) -and $CleanPair -notmatch '^[A-Za-z0-9_-]{4,220}$') {
  throw 'Pair 配对码格式非法'
}

$CleanTicket = $Ticket.Trim()
if (-not [string]::IsNullOrEmpty($CleanTicket) -and $CleanTicket -notmatch '^[A-Za-z0-9._-]{8,256}$') {
  throw 'Ticket 票据格式非法'
}

$CleanVersion = $Version.Trim()
if ($CleanVersion -ne 'latest' -and $CleanVersion -notmatch '^v?\d+\.\d+\.\d+(-[A-Za-z0-9.-]+)?$') {
  throw "Version 版本号格式非法: $CleanVersion"
}

# 架构识别
$isArm64 = ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') -or ($env:PROCESSOR_ARCHITEW6432 -eq 'ARM64')
$arch = if ($isArm64) { 'aarch64' } else { 'x86_64' }

$dir = if (-not [string]::IsNullOrWhiteSpace($InstallDir)) {
  $InstallDir.Trim()
} else {
  Join-Path $env:LOCALAPPDATA 'nexus-mcp-node'
}
New-Item -ItemType Directory -Force -Path $dir | Out-Null

$tmpBin = Join-Path $dir ("nexus-node.download." + $PID + ".exe")
$targetExe = Join-Path $dir 'nexus-node.exe'
$fromServer = $false

# 1. 尝试主控服务端直出（仅当指定 Server 且 Source != github）
if (-not [string]::IsNullOrEmpty($CleanServer) -and $Source -ne 'github') {
  $authQs = ''
  if (-not [string]::IsNullOrEmpty($CleanTicket)) {
    $authQs = '&ticket=' + [Uri]::EscapeDataString($CleanTicket)
  } elseif (-not [string]::IsNullOrEmpty($CleanPair)) {
    $authQs = '&code=' + [Uri]::EscapeDataString($CleanPair)
  }
  $binUrl = "$CleanServer/node/bin?os=windows&arch=$arch$authQs"
  Write-Host "[1/3] 正在尝试从主控拉取节点客户端 ($arch)..." -ForegroundColor Cyan
  try {
    $resp = Invoke-WebRequest -Uri $binUrl -OutFile $tmpBin -PassThru -UseBasicParsing
    $expectedSha = $resp.Headers['X-Nexus-Sha256']
    if ($expectedSha -is [array]) { $expectedSha = $expectedSha[0] }
    if ([string]::IsNullOrWhiteSpace($expectedSha)) {
      throw '服务端响应缺少 X-Nexus-Sha256 校验头'
    }
    $actualSha = (Get-FileHash -Algorithm SHA256 -Path $tmpBin).Hash.ToLowerInvariant()
    if ($actualSha -ne "$expectedSha".Trim().ToLowerInvariant()) {
      throw "服务端客户端 SHA-256 校验失败（期望 $expectedSha，实际 $actualSha）"
    }
    $fromServer = $true
  } catch {
    Remove-Item -Force $tmpBin -ErrorAction SilentlyContinue
    $sc = if ($_.Exception.Response -and $_.Exception.Response.StatusCode) { [int]$_.Exception.Response.StatusCode } else { 0 }
    if ($Source -eq 'server' -or ($sc -ne 404 -and $sc -ne 0)) {
      throw
    }
    Write-Host '主控未托管当前架构二进制，自动回退至 GitHub Releases...' -ForegroundColor Yellow
  }
}

# 2. 回退 GitHub Releases（强制 SHA-256 校验通过后才解压）
if (-not $fromServer) {
  Write-Host '[1/3] 正在从 GitHub Releases 下载并校验 Windows 客户端...' -ForegroundColor Cyan
  if ($CleanVersion -eq 'latest') {
    $latestResp = Invoke-WebRequest -Uri "https://github.com/$Repo/releases/latest" -MaximumRedirection 5 -UseBasicParsing
    $finalUri = if ($latestResp.BaseResponse.ResponseUri) { $latestResp.BaseResponse.ResponseUri.AbsoluteUri } else { $latestResp.BaseResponse.RequestMessage.RequestUri.AbsoluteUri }
    if ($finalUri -match '/releases/tag/([^/?#]+)') {
      $tag = $matches[1]
    } else {
      throw '无法解析 GitHub Releases 最新版本号'
    }
  } else {
    $tag = if ($CleanVersion.StartsWith('v')) { $CleanVersion } else { "v$CleanVersion" }
  }
  $ver = $tag.TrimStart('v')
  $zipName = "nexus-mcp-$ver-win64.zip"
  $sumName = 'SHA256SUMS-win64.txt'
  $ghBase = "https://github.com/$Repo/releases/download/$tag"
  $zipTmp = Join-Path $dir ("nexus-mcp." + $PID + ".zip")
  $sumTmp = Join-Path $dir ("SHA256SUMS." + $PID + ".txt")
  $extDir = Join-Path $dir ("extract." + $PID)
  try {
    Invoke-WebRequest -Uri "$ghBase/$zipName" -OutFile $zipTmp -UseBasicParsing
    Invoke-WebRequest -Uri "$ghBase/$sumName" -OutFile $sumTmp -UseBasicParsing
    $sumLine = Get-Content -Path $sumTmp | Where-Object { $_ -match [regex]::Escape($zipName) } | Select-Object -First 1
    if (-not $sumLine) {
      throw "SHA256SUMS 中缺少 $zipName 条目"
    }
    $expectedGhSha = ($sumLine -split '\s+')[0].Trim().ToLowerInvariant()
    if ($expectedGhSha -notmatch '^[0-9a-f]{64}$') {
      throw "SHA256SUMS 中的哈希格式非法: $expectedGhSha"
    }
    $actualGhSha = (Get-FileHash -Algorithm SHA256 -Path $zipTmp).Hash.ToLowerInvariant()
    if ($actualGhSha -ne $expectedGhSha) {
      throw "GitHub 安装包 SHA-256 校验失败（期望 $expectedGhSha，实际 $actualGhSha）"
    }
    Expand-Archive -Path $zipTmp -DestinationPath $extDir -Force
    $found = Get-ChildItem -Path $extDir -Recurse -File -Filter 'nexus-node.exe' | Select-Object -First 1
    if (-not $found) {
      $found = Get-ChildItem -Path $extDir -Recurse -File -Filter 'nexus-server.exe' | Select-Object -First 1
    }
    if (-not $found) {
      throw '压缩包内未找到 nexus-node.exe 或 nexus-server.exe'
    }
    Copy-Item -Force -Path $found.FullName -Destination $tmpBin
  } catch {
    Remove-Item -Force $tmpBin -ErrorAction SilentlyContinue
    throw
  } finally {
    Remove-Item -Force $zipTmp, $sumTmp -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $extDir -ErrorAction SilentlyContinue
  }
}

# 3. 原子部署并注册后台节点
Write-Host '[2/3] 正在部署本地节点程序...' -ForegroundColor Cyan
$pidFile = Join-Path $dir 'node.pid'
if (Test-Path $pidFile) {
  $rawPid = Get-Content $pidFile -ErrorAction SilentlyContinue | Select-Object -First 1
  $oldPid = if ($null -ne $rawPid) { "$rawPid".Trim() } else { '' }
  if ($oldPid -match '^\d+$') {
    $proc = Get-Process -Id ([int]$oldPid) -ErrorAction SilentlyContinue
    if ($proc -and ($proc.ProcessName -eq 'nexus-node' -or $proc.ProcessName -eq 'nexus-server')) {
      Stop-Process -Id ([int]$oldPid) -Force -ErrorAction SilentlyContinue
      Start-Sleep -Milliseconds 300
    }
  }
}

$moved = $false
for ($i = 0; $i -lt 8; $i++) {
  try {
    Move-Item -Force -Path $tmpBin -Destination $targetExe
    $moved = $true
    break
  } catch {
    if ($i -eq 7) {
      Remove-Item -Force $tmpBin -ErrorAction SilentlyContinue
      throw
    }
    Start-Sleep -Milliseconds 250
  }
}
if (-not $moved) {
  throw "替换 $targetExe 失败"
}

$nodeArgs = @('--mode', 'node', '--install')
if ($Knock) {
  if ([string]::IsNullOrEmpty($CleanServer)) {
    throw '使用 -Knock 时必须同时指定 -Server'
  }
  $nodeArgs += @('--knock', $CleanServer)
} elseif (-not [string]::IsNullOrEmpty($CleanPair)) {
  if (-not [string]::IsNullOrEmpty($CleanServer)) {
    $nodeArgs += @('--server', $CleanServer)
  }
  $nodeArgs += @('--pair', $CleanPair)
} else {
  Write-Host '未指定 -Pair 或 -Knock，已完成二进制安装。' -ForegroundColor Green
  exit 0
}

Write-Host '[3/3] 正在完成配对并注册后台常驻服务...' -ForegroundColor Cyan
& $targetExe @nodeArgs
if ($LASTEXITCODE -ne 0) {
  throw "节点配对或安装失败（退出码 $LASTEXITCODE）"
}
Write-Host '✓ Nexus MCP 节点已接入并在后台静默运行！' -ForegroundColor Green
