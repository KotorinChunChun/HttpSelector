param(
    [switch]$SkipInstaller,
    [string]$CompilerPath
)

$ErrorActionPreference = 'Stop'
$ProjectRoot = Resolve-Path (Join-Path $PSScriptRoot "..\..\")
Push-Location $ProjectRoot
try {
    cargo fmt --all -- --check
    cargo test
    cargo clippy --all-targets -- -D warnings
    cargo build --release

    if (-not $SkipInstaller) {
        $CompilerCandidates = @(
            (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
            "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
            "C:\Program Files\Inno Setup 6\ISCC.exe"
        )
        $Compiler = if ($CompilerPath) { (Get-Item -LiteralPath $CompilerPath).FullName } else {
            $CompilerCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        }
        if (-not $Compiler) {
            throw "Inno Setupが見つかりません。-CompilerPathでISCC.exeを指定してください。-SkipInstallerでexeだけを作成できます。"
        }
        $version = (Get-Content -LiteralPath 'tool.json' -Raw | ConvertFrom-Json).version
        if ($version -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)?$') { throw '製品版が不正です。' }
        & $Compiler "-DAppVersion=$version" "installer.iss"
        if ($LASTEXITCODE) { throw '単体版の生成に失敗しました。' }
    }
} finally {
    Pop-Location
}
