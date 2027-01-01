[CmdletBinding()]
param(
    [switch]$SkipTests,
    [switch]$SkipBenchmark,
    [switch]$SkipInstaller,
    [switch]$SkipGuardrails,
    [switch]$StrictGuardrails,
    [switch]$AllowDownload,
    [string]$OutputDirectory = 'artifacts/houki'
)

$ErrorActionPreference = 'Stop'

function Copy-VerifiedFile {
    param([string]$Source, [string]$Destination)
    if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
        throw "Source file missing: $Source"
    }
    $parent = [IO.Path]::GetDirectoryName($Destination)
    if ($parent) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
    $srcHash = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash
    $dstHash = (Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash
    if ($srcHash -ne $dstHash) {
        throw "Copy integrity check failed for $Destination"
    }
}

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path -LiteralPath $cargoBin) -and -not (($env:PATH -split ';') -contains $cargoBin)) {
    $env:PATH = "$cargoBin;$env:PATH"
}
if (-not $env:CMAKE) {
    $pathCmake = (Get-Command cmake -ErrorAction SilentlyContinue).Source
    if ($pathCmake) {
        $env:CMAKE = $pathCmake
    } else {
        $vsCmake = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe'
        if (Test-Path -LiteralPath $vsCmake) {
            $env:CMAKE = $vsCmake
        }
    }
}

$stage = $null
Push-Location $PSScriptRoot
try {
    if (-not $SkipInstaller) {
        $makensis = (Get-Command makensis -CommandType Application -ErrorAction SilentlyContinue).Source
        if (-not $makensis) {
            $makensis = 'C:\Program Files (x86)\NSIS\makensis.exe', 'C:\Program Files\NSIS\makensis.exe' |
                Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
        }
        if (-not $makensis) {
            throw 'NSIS 3 is required to build the installer. Install NSIS or pass -SkipInstaller for the portable package only.'
        }
    }

    # Discord's official binary implements DAVE (loaded dynamically by aaacord-voice).
    $dave = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../.tools/dave-1.3.0'))
    $dll = Join-Path $dave 'bin/libdave.dll'
    $expectedDllHash = '1764d01a717acc27e6f89d168b26674289999b36ff4690fd963e8c4acf84602e'
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        if (-not $AllowDownload) {
            throw "Missing $dll. Pass -AllowDownload to fetch discord/libdave v1.3.0 (offline by default)."
        }
        $toolsDir = [IO.Path]::GetDirectoryName($dave)
        New-Item -ItemType Directory -Path $toolsDir -Force | Out-Null
        $zip = "$dave.zip"
        $source = 'https://github.com/discord/libdave/releases/download/v1.3.0/cpp/libdave-Windows-X64-boringssl.zip'
        Invoke-WebRequest -UseBasicParsing -Uri $source -OutFile $zip
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne '82993c4a9e5836f1dca01b4f7afeba72454321034dc41fda74bc239f620be6a2') {
            throw 'Unexpected libdave release checksum.'
        }
        Expand-Archive -LiteralPath $zip -DestinationPath $dave -Force
    }
    if ((Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash -ne $expectedDllHash) {
        throw 'Unexpected libdave DLL checksum.'
    }

    $cargoToml = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml') -Raw
    $version = $null
    if ($cargoToml -match '(?ms)^\[workspace\.package\]\r?\n(.*?)(?=^\[|\z)') {
        $section = $Matches[1]
        if ($section -match '(?m)^\s*version\s*=\s*"([^"]+)"') {
            $version = $Matches[1]
        }
    }
    if (-not $version) {
        throw 'Could not read [workspace.package] version from Cargo.toml.'
    }

    $artifacts = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot 'artifacts'))
    $stage = Join-Path $artifacts ('stage-' + [guid]::NewGuid().ToString('N'))
    $package = Join-Path $stage 'package'
    New-Item -ItemType Directory -Path $package -Force | Out-Null

    if (-not $SkipTests) {
        & cargo test --workspace
        if ($LASTEXITCODE -ne 0) { throw 'Workspace tests failed.' }
    }

    & cargo build --release -p aaacord
    if ($LASTEXITCODE -ne 0) { throw 'Houki release build failed.' }

    $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $targetDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($targetDir)
    $builtExe = Join-Path $targetDir 'release/houki.exe'
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "Release binary not found at $builtExe"
    }

    $twemoji = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../assets/twemoji-17.0.3.zip'))
    $daveLicenses = Join-Path $dave 'licenses'
    $licenseFiles = @(
        @{ Source = (Join-Path $daveLicenses 'libdave'); Relative = 'licenses\libdave.txt' },
        @{ Source = (Join-Path $daveLicenses 'boringssl'); Relative = 'licenses\boringssl.txt' },
        @{ Source = (Join-Path $daveLicenses 'mlspp'); Relative = 'licenses\mlspp.txt' },
        @{ Source = (Join-Path $daveLicenses 'nlohmann-json'); Relative = 'licenses\nlohmann-json.txt' },
        @{ Source = (Join-Path $PSScriptRoot 'licenses/twemoji.txt'); Relative = 'licenses\twemoji.txt' },
        @{ Source = (Join-Path $PSScriptRoot 'licenses/discord-emoji.txt'); Relative = 'licenses\discord-emoji.txt' }
    )

    $exe = Join-Path $package 'houki.exe'
    Copy-VerifiedFile -Source $builtExe -Destination $exe
    Copy-VerifiedFile -Source $dll -Destination (Join-Path $package 'libdave.dll')
    Copy-VerifiedFile -Source $twemoji -Destination (Join-Path $package 'assets\twemoji-17.0.3.zip')
    foreach ($lic in $licenseFiles) {
        Copy-VerifiedFile -Source $lic.Source -Destination (Join-Path $package $lic.Relative)
    }

    $required = @('houki.exe', 'libdave.dll', 'assets\twemoji-17.0.3.zip') + @($licenseFiles | ForEach-Object { $_.Relative })
    foreach ($name in $required) {
        if (-not (Test-Path -LiteralPath (Join-Path $package $name) -PathType Leaf)) {
            throw "Package missing $name"
        }
    }

    if (-not $SkipBenchmark) {
        $report = Join-Path $artifacts 'benchmark.txt'
        $err = Join-Path $artifacts 'benchmark-errors.txt'
        $smoke = Start-Process -FilePath $exe -ArgumentList '--bench' -WorkingDirectory $package -WindowStyle Hidden -Wait -PassThru -RedirectStandardOutput $report -RedirectStandardError $err
        if ($smoke.ExitCode -ne 0) {
            if (Test-Path -LiteralPath $err -PathType Leaf) {
                Get-Content -LiteralPath $err
            }
            throw "Published application benchmark failed with exit code $($smoke.ExitCode)."
        }
        Get-Content -LiteralPath $report
        if (-not $SkipGuardrails) {
            $text = Get-Content -LiteralPath $report -Raw
            $guardrails = @(
                @{ Name = 'start to first frame'; Pattern = 'start to first frame: ([\d.]+) ms'; Group = 1; Limit = 400.0; Unit = 'ms' },
                @{ Name = 'warm switch median'; Pattern = 'warm tab switch.*median ([\d.]+) ms, p95 ([\d.]+) ms'; Group = 1; Limit = 2.0; Unit = 'ms' },
                @{ Name = 'warm switch p95'; Pattern = 'warm tab switch.*median ([\d.]+) ms, p95 ([\d.]+) ms'; Group = 2; Limit = 4.0; Unit = 'ms' },
                @{ Name = 'idle CPU'; Pattern = 'idle CPU over 5 s: ([\d.]+) ms'; Group = 1; Limit = 5.0; Unit = 'ms' },
                @{ Name = 'private memory'; Pattern = 'private memory, demo idle: ([\d.]+) MiB'; Group = 1; Limit = 90.0; Unit = 'MiB' }
            )
            $violations = @()
            foreach ($g in $guardrails) {
                if ($text -match $g.Pattern) {
                    $value = [double]::Parse($Matches[$g.Group], [Globalization.CultureInfo]::InvariantCulture)
                    if ($value -gt $g.Limit) {
                        $violations += "$($g.Name) $value $($g.Unit) > $($g.Limit) $($g.Unit)"
                    }
                } else {
                    $violations += "$($g.Name) metric missing from benchmark output"
                }
            }
            if ($violations.Count -gt 0) {
                $message = 'Benchmark guardrail exceeded: ' + ($violations -join '; ')
                if ($StrictGuardrails) { throw $message }
                Write-Warning $message
            }
        }
    }

    $output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
    $targetExe = Join-Path $output 'houki.exe'
    if (Get-Process -Name houki -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $targetExe }) {
        $output = Join-Path $artifacts ('windows-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
        Write-Host "Running Houki kept intact. Publishing to $output"
    }
    New-Item -ItemType Directory -Path (Join-Path $output 'licenses') -Force | Out-Null
    foreach ($name in $required) {
        Copy-VerifiedFile -Source (Join-Path $package $name) -Destination (Join-Path $output $name)
    }

    $archive = Join-Path $artifacts "houki-$version-win-x64.zip"
    # A scanner can hold the freshly run program open for a moment. Keep the last archive until
    # the new one is whole.
    $pending = Join-Path $stage 'package.zip'
    for ($try = 1; ; $try++) {
        try {
            Compress-Archive -Path (Join-Path $package '*') -DestinationPath $pending -CompressionLevel Optimal -Force -ErrorAction Stop
            break
        } catch {
            if ($try -ge 5) { throw }
            Start-Sleep -Seconds 2
        }
    }
    Move-Item -LiteralPath $pending -Destination $archive -Force
    $outputs = @((Join-Path $output 'houki.exe'), $archive)
    if (-not $SkipInstaller) {
        $viVersion = ($version -replace '[-+].*$', '') + '.0'
        # NSIS warns about an output named setup.exe.
        $setup = Join-Path $stage "houki-$version-win-x64-setup.exe"
        $icon = Join-Path $PSScriptRoot 'crates/app/assets/houki.ico'
        $scriptPath = Join-Path $PSScriptRoot '../packaging/windows/installer.nsi'
        $installer = Join-Path $artifacts "houki-$version-win-x64-setup.exe"
        & $makensis "/DVERSION=$version" "/DVI_VERSION=$viVersion" "/DSOURCE_DIR=$package" `
            "/DICON_PATH=$icon" "/DOUT_FILE=$setup" $scriptPath
        if ($LASTEXITCODE -ne 0) { throw 'NSIS installer build failed.' }

        # Both paths are on the same volume. Keep an existing installer intact until replacement.
        if ([IO.File]::Exists($installer)) {
            [IO.File]::Replace($setup, $installer, [System.Management.Automation.Language.NullString]::Value)
        } else {
            [IO.File]::Move($setup, $installer)
        }
        $outputs += $installer
    }
    Get-Item -LiteralPath $outputs | Select-Object FullName, Length
} finally {
    # Remove only the scratch directory created by this run, even after a strict failure.
    if ($stage -and (Test-Path -LiteralPath $stage)) {
        $resolved = (Resolve-Path -LiteralPath $stage).Path
        if ([IO.Path]::GetDirectoryName($resolved) -eq $artifacts -and [IO.Path]::GetFileName($resolved) -match '^stage-[a-f0-9]{32}$') {
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
    Pop-Location
}
