<#
.SYNOPSIS
Install Chasm from the latest release package, from an extracted package, or from this checkout.
.EXAMPLE
.\install.ps1
Download the latest release package, check its SHA-256 and install it. From an extracted package, install that package.
.EXAMPLE
.\install.ps1 -WithDebugger
Install target\release\chasm.exe and the locally built Rust debugger, without Python.
.EXAMPLE
.\install.ps1 -WithDebugger -WithLegacyPythonDebugger
Also install the optional legacy Python worker; this requires uv and Python 3.12.
.EXAMPLE
.\install.ps1 -NativeOnly -WithNativeDebugger -DryRun
Preview a checkout install with the locally built native debugger.
#>
[CmdletBinding()]
param(
    [switch]$WithDebugger,
    [switch]$NativeOnly,
    [switch]$WithNativeDebugger,
    [switch]$WithLegacyPythonDebugger,
    [switch]$DryRun,
    [switch]$NoPath
)
$ErrorActionPreference = 'Stop'

function Test-ChasmInstallPackage([string]$Directory) {
    if (-not $Directory) { return $false }
    $marker = Join-Path $Directory 'chasm-package.txt'
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) { return $false }
    $first = Get-Content -LiteralPath $marker -TotalCount 1 -ErrorAction SilentlyContinue
    return ($null -ne $first -and $first.Trim() -ceq 'chasm-install-package-v1')
}

$packageRoot = if ($PSScriptRoot -and (Test-ChasmInstallPackage $PSScriptRoot)) { $PSScriptRoot } else { $null }
if ($packageRoot -and -not ($WithDebugger -or $NativeOnly)) { $WithDebugger = $true }
if ($WithDebugger -and $NativeOnly) { throw 'Choose either -WithDebugger or -NativeOnly.' }
$installDir = Join-Path $env:LOCALAPPDATA 'Chasm'
$destination = Join-Path $installDir 'chasm.exe'
$worker = Join-Path $installDir 'debugger'
$nativeWorker = Join-Path $installDir 'native-debugger'
$skills = Join-Path $installDir 'skills'
$checkout = $WithDebugger -or $NativeOnly
if ($WithNativeDebugger -and -not $checkout) { throw '-WithNativeDebugger requires a checkout install (-WithDebugger or -NativeOnly).' }
if ($WithLegacyPythonDebugger -and -not $WithDebugger) { throw '-WithLegacyPythonDebugger requires -WithDebugger.' }
$installNative = $WithDebugger -or $WithNativeDebugger
if ($packageRoot) {
    if ($WithLegacyPythonDebugger) {
        throw 'The installation package does not include the optional legacy Python worker. Use the checkout installer for that mode.'
    }
    $sourceBinary = Join-Path $packageRoot 'chasm.exe'
    $sourceWorker = Join-Path $packageRoot 'debugger'
    $sourceNative = Join-Path $packageRoot 'native-debugger'
    $sourceSkill = Join-Path $packageRoot 'skills\chasm-bugbounty'
} elseif ($checkout) {
    if (-not $PSScriptRoot) { throw 'Run install.ps1 from a complete checkout for -WithDebugger or -NativeOnly.' }
    $sourceBinary = Join-Path $PSScriptRoot 'target\release\chasm.exe'
    $sourceWorker = Join-Path $PSScriptRoot 'debugger'
    $sourceNative = Join-Path $PSScriptRoot 'native-debugger\target\release'
    $sourceSkill = Join-Path $PSScriptRoot '.agents\skills\chasm-bugbounty'
} else {
    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
        throw 'The release package is for x64 Windows. Build from source: https://github.com/ChasmHQ/chasm#build-from-source'
    }
    $base = if ($env:CHASM_RELEASE_URL) { $env:CHASM_RELEASE_URL } else { 'https://github.com/ChasmHQ/chasm/releases/latest/download' }
    $archive = 'chasm-windows-x64.zip'
    Write-Host "Release package: $base/$archive"
    if ($DryRun) {
        Write-Host "Dry run: a real install would check its SHA-256 and install to $installDir"
        return
    }
    $download = Join-Path ([IO.Path]::GetTempPath()) ('chasm-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $download | Out-Null
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        try {
            foreach ($name in @("$archive.sha256", $archive)) {
                Invoke-WebRequest -UseBasicParsing -Uri "$base/$name" -OutFile (Join-Path $download $name)
            }
        } catch {
            throw "Could not download the release package ($($_.Exception.Message)). If no release is published yet, build from source: https://github.com/ChasmHQ/chasm#build-from-source"
        }
        $expected = ((Get-Content -LiteralPath (Join-Path $download "$archive.sha256") -TotalCount 1) -split '\s')[0]
        $actual = (Get-FileHash -LiteralPath (Join-Path $download $archive) -Algorithm SHA256).Hash
        if ($expected -notmatch '^[0-9a-fA-F]{64}$' -or $actual -ne $expected) { throw 'The downloaded package does not match its SHA-256. Nothing was installed.' }
        Expand-Archive -LiteralPath (Join-Path $download $archive) -DestinationPath (Join-Path $download 'package')
        $package = @(Get-ChildItem -LiteralPath (Join-Path $download 'package') -Directory)
        if ($package.Count -ne 1 -or -not (Test-ChasmInstallPackage $package[0].FullName)) { throw 'The downloaded archive is not a Chasm installation package.' }
        # A separate process, so that this policy applies to the package's own script only.
        $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $package[0].FullName 'install.ps1'))
        if ($NoPath) { $arguments += '-NoPath' }
        & (Join-Path $PSHOME 'powershell.exe') @arguments
        if ($LASTEXITCODE -ne 0) { throw 'The package installer did not finish.' }
    } finally {
        Remove-Item -LiteralPath $download -Recurse -Force
    }
    return
}
# Visual C++ runtime DLLs that an installation package carries beside each program.
$runtime = @(if ($packageRoot) {
    'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll' | Where-Object { Test-Path -LiteralPath (Join-Path $packageRoot $_) -PathType Leaf }
})
$assets = @('examples\mainnet\synthetic-replay.json', 'examples\web-debugger\source-replay.json',
    'examples\web-debugger\build-info.json', 'examples\web-debugger\WorkshopVault.sol')
$skill = @('SKILL.md', 'references\quickstart.md', 'references\native-workspace.md')
if ($packageRoot) { Write-Host "Installation package: $packageRoot" }
Write-Host "Binary: $sourceBinary -> $destination"
if ($WithLegacyPythonDebugger) {
    Write-Host "Legacy Python worker: $sourceWorker -> $worker (private venv; dependencies may be downloaded)"
}
if ($installNative) {
    Write-Host "Native debugger: $sourceNative -> $nativeWorker (local binaries, no download)"
    Write-Host "Offline debugger assets: $sourceWorker -> $worker"
    Write-Host "AI skill: $sourceSkill -> $skills\chasm-bugbounty"
} else {
    Write-Host 'No debugger will be installed or updated.'
}

function Get-ApplicationCommand([string]$Name) {
    return Get-Command -Name $Name -CommandType Application -ErrorAction SilentlyContinue
}

function Test-Prerequisites {
    $missing = @()
    Write-Host 'Checking prerequisites...'
    if ($WithLegacyPythonDebugger) {
        $missingLegacy = @()
        foreach ($tool in @('uv', 'cargo')) {
            if (Get-ApplicationCommand $tool) { Write-Host "  [ok] $tool is available in PATH." }
            else { Write-Host "  [warn] $tool is missing from PATH."; $missingLegacy += $tool }
        }
        if ($missingLegacy.Count -gt 0) {
            if ($DryRun) { Write-Host '  Dry run: a real legacy install would stop because uv and cargo are required.' }
            else { throw 'Install uv and Rust 1.91+ (including the MSVC build tools) before setting up the worker.' }
        }
        Write-Host '  [info] Legacy Python worker: Python 3.12 is required only for this optional mode.'
    } else {
        Write-Host '  [ok] Python: not required for the native install (desktop and Rust debugger need no Python runtime).'
    }
    if ($runtime.Count -gt 0) {
        Write-Host '  [ok] Visual C++ runtime: included in this package.'
    } elseif (@('msvcp140.dll', 'vcruntime140.dll') | Where-Object { -not (Test-Path -LiteralPath (Join-Path $env:SystemRoot "System32\$_") -PathType Leaf) }) {
        Write-Host '  [warn] Visual C++ runtime is missing. Chasm will not start without it: https://aka.ms/vs/17/release/vc_redist.x64.exe'
        $missing += 'Visual C++ runtime'
    } else {
        Write-Host '  [ok] Visual C++ runtime is installed.'
    }
    $missingFoundry = @()
    foreach ($tool in @('forge', 'anvil', 'cast')) {
        if (-not (Get-ApplicationCommand $tool)) { $missingFoundry += $tool }
    }
    if ($missingFoundry.Count -eq 0) {
        Write-Host '  [ok] Foundry: forge, anvil and cast are available in PATH.'
    } else {
        Write-Host ("  [warn] Foundry: missing {0} in PATH. Chasm requires Foundry: https://getfoundry.sh" -f ($missingFoundry -join ', '))
        $missing += 'Foundry (' + ($missingFoundry -join ', ') + ')'
    }
    if (Get-ApplicationCommand 'git') {
        Write-Host '  [ok] Git is available in PATH (needed to install Solidity libraries).'
    } else {
        Write-Host '  [warn] Git is missing from PATH. Git is required to install Solidity libraries.'
        $missing += 'Git'
    }
    if ($missing.Count -gt 0) {
        if ($DryRun) {
            Write-Host ("Dry run: a real install would ask to continue without: {0}" -f ($missing -join ', '))
        # Without a console Read-Host returns nothing, which must not count as yes.
        } elseif ([string](Read-Host ("Missing prerequisites: {0}. Continue installation anyway? (y/N)" -f ($missing -join ', '))) -notmatch '^[Yy]$') {
            throw 'Installation cancelled. Install what is missing, or answer y to continue without it.'
        }
    }
}

Test-Prerequisites
if ($DryRun) { return }

# Refuse any linked destination or parent before creating directories or files.
function Assert-NoReparseAncestors([string]$Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Refusing to install through a linked path: $current"
        }
        $parent = [IO.Directory]::GetParent($current)
        $current = if ($parent) { $parent.FullName } else { $null }
    }
}
Assert-NoReparseAncestors $destination
if ($installNative) {
    Assert-NoReparseAncestors $worker
    Assert-NoReparseAncestors $nativeWorker
    Assert-NoReparseAncestors $skills
}

if ($installNative) {
    foreach ($folder in @($nativeWorker, $worker, $skills)) {
        if (Get-Item -LiteralPath $folder -Force -ErrorAction SilentlyContinue) {
            throw "Refusing to replace $folder. To update Chasm, run uninstall.ps1 first; it keeps workspaces and wallets."
        }
    }
    foreach ($name in @('chasm-native.exe', 'chasm-native-worker.exe')) {
        if (-not (Test-Path -LiteralPath (Join-Path $sourceNative $name) -PathType Leaf)) { throw "Missing native debugger binary: $name" }
    }
    foreach ($asset in $assets) {
        if (-not (Test-Path -LiteralPath (Join-Path $sourceWorker $asset) -PathType Leaf)) { throw "Missing debugger asset: $asset" }
    }
    foreach ($file in $skill) {
        if (-not (Test-Path -LiteralPath (Join-Path $sourceSkill $file) -PathType Leaf)) { throw "Missing AI skill file: $file" }
    }
}
if (-not (Test-Path -LiteralPath $sourceBinary -PathType Leaf)) {
    throw 'No matching release executable. Run cargo build --release --locked in this checkout first.'
}
if ($WithLegacyPythonDebugger) {
    foreach ($file in (@('uv.lock', 'Cargo.lock', 'pyproject.toml', 'rust\python\Cargo.toml') + $assets)) {
        if (-not (Test-Path -LiteralPath (Join-Path $sourceWorker $file) -PathType Leaf)) { throw "Missing checkout file: debugger\$file" }
    }
}

$parentItem = Get-Item -LiteralPath $installDir -Force -ErrorAction SilentlyContinue
if ($parentItem -and ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw "Refusing to install through a linked directory: $installDir"
}
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
$destItem = Get-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue
if ($destItem -and ($destItem.PSIsContainer -or ($destItem.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
    throw "Refusing to overwrite non-regular destination: $destination"
}
$tmp = Join-Path $installDir ([Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $staged = Join-Path $tmp 'chasm.exe'
    Copy-Item -LiteralPath $sourceBinary -Destination $staged

    if ($installNative) {
        New-Item -ItemType Directory -Path $worker | Out-Null
        Set-Content -LiteralPath (Join-Path $worker '.chasm-installed') -Value 'chasm-desktop-worker-v1' -Encoding Ascii
        Write-Host 'If setup fails, inspect the staged worker directories before retrying.'
        foreach ($asset in $assets) {
            $target = Join-Path $worker $asset
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
            Copy-Item -LiteralPath (Join-Path $sourceWorker $asset) -Destination $target
        }
    }
    if ($WithLegacyPythonDebugger) {
        # A venv's entry points contain absolute paths. Build it at its final location.
        $venv = Join-Path $worker '.venv'
        $python = Join-Path $venv 'Scripts\python.exe'
        $oldEnv = $env:UV_PROJECT_ENVIRONMENT
        try {
            $env:UV_PROJECT_ENVIRONMENT = $venv
            & uv sync --project $sourceWorker --python 3.12 --locked --no-dev --no-install-project
            if ($LASTEXITCODE -ne 0) { throw 'Could not install the locked Python dependencies.' }
        } finally { $env:UV_PROJECT_ENVIRONMENT = $oldEnv }
        Push-Location -LiteralPath $sourceWorker
        try {
            # Match the build backend in debugger/uv.lock, outside the runtime venv.
            & uv tool run --from 'maturin==1.15.0' maturin build --release --locked --interpreter $python --out $tmp
            if ($LASTEXITCODE -ne 0) { throw 'Failed to build the REVM worker wheel.' }
        } finally { Pop-Location }
        $wheels = @(Get-ChildItem -LiteralPath $tmp -Filter '*.whl' -File)
        if ($wheels.Count -ne 1) { throw 'Expected one worker wheel from maturin.' }
        & uv pip install --no-index --no-deps --python $python $wheels[0].FullName
        if ($LASTEXITCODE -ne 0) { throw 'Failed to install the local worker wheel.' }
        & $python -I -c 'from chasm_debugger import _revm, web_service'
        if ($LASTEXITCODE -ne 0) { throw 'The installed REVM worker could not be imported.' }
    }
    if ($installNative) {
        New-Item -ItemType Directory -Path $nativeWorker | Out-Null
        Set-Content -LiteralPath (Join-Path $nativeWorker '.chasm-installed') -Value 'chasm-native-debugger-v1' -Encoding Ascii
        foreach ($name in @('chasm-native.exe', 'chasm-native-worker.exe')) {
            Copy-Item -LiteralPath (Join-Path $sourceNative $name) -Destination (Join-Path $nativeWorker $name)
        }
        foreach ($name in $runtime) {
            Copy-Item -LiteralPath (Join-Path $sourceNative $name) -Destination (Join-Path $nativeWorker $name)
        }
        New-Item -ItemType Directory -Path (Join-Path $skills 'chasm-bugbounty\references') | Out-Null
        Set-Content -LiteralPath (Join-Path $skills '.chasm-installed') -Value 'chasm-skills-v1' -Encoding Ascii
        foreach ($file in $skill) {
            Copy-Item -LiteralPath (Join-Path $sourceSkill $file) -Destination (Join-Path $skills "chasm-bugbounty\$file")
        }
    }
    foreach ($name in $runtime) {
        $target = Join-Path $installDir $name
        $targetItem = Get-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        if ($targetItem -and ($targetItem.PSIsContainer -or ($targetItem.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
            throw "Refusing to overwrite non-regular destination: $target"
        }
        Copy-Item -LiteralPath (Join-Path $packageRoot $name) -Destination $target -Force
    }
    if ($destItem) { [IO.File]::Replace($staged, $destination, (Join-Path $tmp 'previous.exe')) }
    else { [IO.File]::Move($staged, $destination) }
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (-not $NoPath -and ($userPath -split ';') -notcontains $installDir) {
    $newPath = (@($userPath, $installDir) | Where-Object { $_ }) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    $env:Path += ";$installDir"
    Write-Host 'Added Chasm to user PATH. Restart your terminal to use the new entry.'
}
if ($installNative) { Write-Host "For AI clients: copy $skills\chasm-bugbounty into the client's skills folder, for example $HOME\.claude\skills." }
Write-Host "Installed $destination. Run: chasm ."
