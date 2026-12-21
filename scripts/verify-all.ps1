<#
.SYNOPSIS
    GhostHand 2.0 统一构建与测试验收脚本（对齐《GhostHand-2.0-10 迁移修补计划》第一阶段第 3 条）。

.DESCRIPTION
    按 go.work 声明的模块逐个执行 Go 测试，再执行 Rust workspace 测试编译与 Windows Helper
    dotnet build。默认连续执行三轮并把每轮日志保留在 `artifacts/verify/<时间戳>/`，任一命令
    失败都会记录完整 stdout/stderr 后以非零退出码结束，绝不依赖重试掩盖失败。

    仓库根目录不是 Go module，因此 Go 测试必须按模块分别执行：
      backend、frontend/core、frontend/launcher、proto

.PARAMETER Rounds
    连续执行轮数，默认 3（计划要求连续三次完整测试通过）。

.PARAMETER Skip
    需要跳过的检查项，可选 `go`、`rust`、`dotnet`。

.PARAMETER NoRestore
    为 dotnet build 追加 `--no-restore`（CI 已提前 restore 时使用）。

.EXAMPLE
    pwsh -NoProfile -File scripts/verify-all.ps1

.EXAMPLE
    pwsh -NoProfile -File scripts/verify-all.ps1 -Rounds 1 -Skip dotnet
#>
[CmdletBinding()]
param(
    [ValidateRange(1, 10)]
    [int]$Rounds = 3,
    [ValidateSet('go', 'rust', 'dotnet')]
    [string[]]$Skip = @(),
    [switch]$NoRestore
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent $PSScriptRoot
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$logRoot = Join-Path $repoRoot (Join-Path 'artifacts/verify' $stamp)
New-Item -ItemType Directory -Force -Path $logRoot | Out-Null

# go.work 中声明的四个 module；根目录不是 Go module，禁止在仓库根执行 `go test ./...`。
$goModules = @('backend', 'frontend/core', 'frontend/launcher', 'proto')
$helperProject = Join-Path $repoRoot 'frontend/helper-windows/GhostHand.Helper/GhostHand.Helper.csproj'

$results = [System.Collections.Generic.List[object]]::new()

function Invoke-VerifyStep {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$WorkingDirectory,
        [Parameter(Mandatory)][string[]]$Command,
        [string]$LogFile
    )

    if (-not $LogFile) {
        $safe = ($Name -replace '[^A-Za-z0-9._-]', '_')
        $LogFile = Join-Path $logRoot ($safe + '.log')
    }

    Write-Host "==> $Name" -ForegroundColor Cyan
    Write-Host "    cwd: $WorkingDirectory"
    Write-Host "    cmd: $($Command -join ' ')"
    $started = Get-Date
    Push-Location -LiteralPath $WorkingDirectory
    try {
        & $Command[0] @($Command[1..($Command.Count - 1)]) *>&1 |
            Tee-Object -FilePath $LogFile -Append
        $exit = $LASTEXITCODE
    }
    finally {
        Pop-Location
    }
    $elapsed = (Get-Date) - $started
    $ok = $exit -eq 0
    $results.Add([pscustomobject]@{
            Step     = $Name
            ExitCode = $exit
            Seconds  = [math]::Round($elapsed.TotalSeconds, 1)
            Log      = $LogFile
            Ok       = $ok
        })
    if (-not $ok) {
        Write-Host "    FAILED (exit $exit) — see $LogFile" -ForegroundColor Red
    }
    else {
        Write-Host "    ok ($([math]::Round($elapsed.TotalSeconds, 1))s)" -ForegroundColor Green
    }
    return $ok
}

for ($round = 1; $round -le $Rounds; $round++) {
    Write-Host ""
    Write-Host "########## round $round / $Rounds ##########" -ForegroundColor Yellow

    if ($Skip -notcontains 'go') {
        foreach ($module in $goModules) {
            $moduleDir = Join-Path $repoRoot $module
            if (-not (Test-Path -LiteralPath (Join-Path $moduleDir 'go.mod'))) {
                Write-Warning "skip $module (go.mod not found)"
                continue
            }
            $null = Invoke-VerifyStep -Name "go-test-$module-round$round" `
                -WorkingDirectory $moduleDir -Command @('go', 'test', './...')
        }
    }

    if ($Skip -notcontains 'rust') {
        $null = Invoke-VerifyStep -Name "cargo-test-no-run-round$round" `
            -WorkingDirectory $repoRoot -Command @('cargo', 'test', '--workspace', '--no-run')
    }

    if ($Skip -notcontains 'dotnet') {
        $dotnetArgs = @('build', $helperProject)
        if ($NoRestore) { $dotnetArgs += '--no-restore' }
        $null = Invoke-VerifyStep -Name "dotnet-build-helper-round$round" `
            -WorkingDirectory $repoRoot -Command (@('dotnet') + $dotnetArgs)
    }
}

$failed = @($results | Where-Object { -not $_.Ok })
$summaryPath = Join-Path $logRoot 'summary.txt'
$lines = @(
    "GhostHand verify-all summary"
    "generated: $(Get-Date -Format 'o')"
    "rounds: $Rounds"
    "logs: $logRoot"
    ""
)
foreach ($r in $results) {
    $status = if ($r.Ok) { 'PASS' } else { 'FAIL' }
    $lines += ("{0,-5} {1,-46} exit={2,-4} {3,7}s  {4}" -f $status, $r.Step, $r.ExitCode, $r.Seconds, $r.Log)
}
$lines += ""
$lines += if ($failed.Count -eq 0) { 'RESULT: ALL CHECKS PASSED' } else { "RESULT: $($failed.Count) CHECK(S) FAILED" }
$lines | Set-Content -LiteralPath $summaryPath -Encoding utf8
$lines | Write-Host

if ($failed.Count -gt 0) {
    exit 1
}
exit 0
