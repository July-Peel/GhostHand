param(
    [string]$OutDir,
    [string]$Version = '0.5.0',
    [int]$VersionCode = 500,
    [string]$UpdateJson
)

$ErrorActionPreference = 'Stop'
$buildArgs = @('-version', $Version, '-version-code', $VersionCode.ToString())
if ($OutDir) { $buildArgs += @('-out', $OutDir) }
if ($UpdateJson) { $buildArgs += @('-update-json', $UpdateJson) }
& go run (Join-Path $PSScriptRoot 'build-android.go') @buildArgs
exit $LASTEXITCODE
