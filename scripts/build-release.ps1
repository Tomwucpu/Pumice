# 自动探测 Windows SDK 中的 x64 fxc.exe 并执行 pumice 的 Release 构建。
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs
)

$ErrorActionPreference = "Stop"

function Resolve-FxcPath {
    if ($env:GPUI_FXC_PATH -and (Test-Path -LiteralPath $env:GPUI_FXC_PATH)) {
        return $env:GPUI_FXC_PATH
    }

    $fromPath = Get-Command "fxc.exe" -ErrorAction SilentlyContinue
    if ($fromPath -and (Test-Path -LiteralPath $fromPath.Source)) {
        return $fromPath.Source
    }

    $kitRoots = @(
        ${env:ProgramFiles(x86)},
        $env:ProgramFiles
    ) | Where-Object { $_ } | ForEach-Object { Join-Path $_ "Windows Kits\10\bin" }

    $candidates = foreach ($root in $kitRoots) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        Get-ChildItem -LiteralPath $root -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            $exe = Join-Path $_.FullName "x64\fxc.exe"
            if (Test-Path -LiteralPath $exe) {
                $ver = $null
                [void][version]::TryParse($_.Name, [ref]$ver)
                [PSCustomObject]@{
                    Version = if ($ver) { $ver } else { [version]"0.0.0.0" }
                    Name    = $_.Name
                    Path    = $exe
                }
            }
        }
    }

    $best = $candidates | Sort-Object -Property Version, Name -Descending | Select-Object -First 1
    if ($best) {
        return $best.Path
    }

    return $null
}

$fxcPath = Resolve-FxcPath
if (-not $fxcPath) {
    Write-Error "未找到 Windows SDK 的 x64 fxc.exe，请安装 Windows 10/11 SDK 或手动设置 GPUI_FXC_PATH。"
    exit 1
}

$env:GPUI_FXC_PATH = $fxcPath
Write-Host "使用 fxc.exe: $env:GPUI_FXC_PATH"

& cargo build --release --locked -p pumice @CargoArgs
exit $LASTEXITCODE
