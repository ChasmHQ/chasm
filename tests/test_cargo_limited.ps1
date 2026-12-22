param(
    [string]$WrapperPath = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '.review-scripts\cargo-limited.ps1')
)

$ErrorActionPreference = 'Stop'
$WrapperPath = (Resolve-Path -LiteralPath $WrapperPath).ProviderPath
$powerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
if (-not (Test-Path -LiteralPath $powerShell -PathType Leaf)) {
    throw "Windows PowerShell not found: $powerShell"
}

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ('cargo-limited-test-' + [guid]::NewGuid().ToString('N'))
New-Item -Path $tempRoot -ItemType Directory -ErrorAction Stop | Out-Null
$failures = [System.Collections.Generic.List[string]]::new()

try {
    $wrapperSource = [IO.File]::ReadAllText($WrapperPath)
    $commandLine = '    $cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1'
    $linePattern = '(?m)^' + [regex]::Escape($commandLine) + '\r?$'
    $commandMatches = [regex]::Matches($wrapperSource, $linePattern)
    if ($commandMatches.Count -ne 1 -or
        [regex]::Matches($wrapperSource, 'Get-Command\s+cargo(?:\.exe)?\b').Count -ne 1) {
        throw 'Expected exactly one supported cargo.exe Get-Command line in the wrapper; no copy was executed.'
    }
    $fakeCargo = Join-Path $tempRoot 'fake-cargo.ps1'
    $fakeSource = @'
$json = ConvertTo-Json -InputObject ([string[]]$args) -Compress
[IO.File]::WriteAllText($env:TEST_CARGO_CALL, $json)
exit [int]$env:TEST_CARGO_EXIT
'@
    [IO.File]::WriteAllText($fakeCargo, $fakeSource, [Text.UTF8Encoding]::new($false))
    $escapedExecutable = $powerShell.Replace("'", "''")
    $replacement = "    `$cargoCommand = Get-Command -Name '$escapedExecutable' -CommandType Application -ErrorAction Stop | Select-Object -First 1"
    $copyPath = Join-Path $tempRoot 'wrapper-mock.ps1'
    $copySource = $wrapperSource.Remove($commandMatches[0].Index, $commandLine.Length).Insert($commandMatches[0].Index, $replacement)
    [IO.File]::WriteAllText($copyPath, $copySource, [Text.UTF8Encoding]::new($false))
    $wrapperCopies = @{ mock = $copyPath; missing = $WrapperPath }

    $assemblyName = [Reflection.AssemblyName]::new('FixtureJob_' + [guid]::NewGuid().ToString('N'))
    $assembly = [AppDomain]::CurrentDomain.DefineDynamicAssembly($assemblyName, [Reflection.Emit.AssemblyBuilderAccess]::Run)
    $module = $assembly.DefineDynamicModule($assemblyName.Name)
    $fixtureTypeBuilder = $module.DefineType('FixtureJobNative', [Reflection.TypeAttributes]'Public, Abstract, Sealed')
    function Add-FixtureNativeMethod {
        param([string]$Name, [Type]$ReturnType, [Type[]]$ParameterTypes)
        $method = $fixtureTypeBuilder.DefinePInvokeMethod(
            $Name, 'kernel32.dll', $Name,
            [Reflection.MethodAttributes]'Public, Static, PinvokeImpl',
            [Reflection.CallingConventions]::Standard, $ReturnType, $ParameterTypes,
            [Runtime.InteropServices.CallingConvention]::Winapi, [Runtime.InteropServices.CharSet]::Unicode)
        $method.SetImplementationFlags($method.GetMethodImplementationFlags() -bor [Reflection.MethodImplAttributes]::PreserveSig)
    }
    Add-FixtureNativeMethod 'CreateJobObjectW' ([IntPtr]) ([Type[]]@([IntPtr], [string]))
    Add-FixtureNativeMethod 'SetInformationJobObject' ([bool]) ([Type[]]@([IntPtr], [int], [IntPtr], [uint32]))
    Add-FixtureNativeMethod 'AssignProcessToJobObject' ([bool]) ([Type[]]@([IntPtr], [IntPtr]))
    Add-FixtureNativeMethod 'QueryInformationJobObject' ([bool]) ([Type[]]@([IntPtr], [int], [IntPtr], [uint32], [IntPtr]))
    Add-FixtureNativeMethod 'TerminateJobObject' ([bool]) ([Type[]]@([IntPtr], [uint32]))
    Add-FixtureNativeMethod 'CloseHandle' ([bool]) ([Type[]]@([IntPtr]))
    $fixtureNative = $fixtureTypeBuilder.CreateType()

    function New-FixtureJob {
        $job = $fixtureNative::CreateJobObjectW([IntPtr]::Zero, $null)
        if ($job -eq [IntPtr]::Zero) { throw 'Could not create fixture Job Object' }
        try {
            # JOBOBJECT_EXTENDED_LIMIT_INFORMATION has LimitFlags at offset 16.
            $size = if ([IntPtr]::Size -eq 8) { 144 } else { 112 }
            $buffer = [Runtime.InteropServices.Marshal]::AllocHGlobal($size)
            try {
                [Runtime.InteropServices.Marshal]::Copy([byte[]]::new($size), 0, $buffer, $size)
                [Runtime.InteropServices.Marshal]::WriteInt32($buffer, 16, 0x2000)
                if (-not $fixtureNative::SetInformationJobObject($job, 9, $buffer, [uint32]$size)) {
                    throw 'Could not enable kill-on-close for fixture Job Object'
                }
            } finally {
                [Runtime.InteropServices.Marshal]::FreeHGlobal($buffer)
            }
            return $job
        } catch {
            [void]$fixtureNative::CloseHandle($job)
            throw
        }
    }

    function Get-FixtureActiveProcessCount {
        param([IntPtr]$Job)
        $buffer = [Runtime.InteropServices.Marshal]::AllocHGlobal(48)
        try {
            if (-not $fixtureNative::QueryInformationJobObject($Job, 1, $buffer, 48, [IntPtr]::Zero)) {
                throw 'Could not query fixture Job Object processes'
            }
            # ActiveProcesses is at offset 40 in JOBOBJECT_BASIC_ACCOUNTING_INFORMATION.
            return [Runtime.InteropServices.Marshal]::ReadInt32($buffer, 40)
        } finally {
            [Runtime.InteropServices.Marshal]::FreeHGlobal($buffer)
        }
    }

    function Stop-FixtureJob {
        param([IntPtr]$Job)
        try {
            if ((Get-FixtureActiveProcessCount $Job) -gt 0) {
                if (-not $fixtureNative::TerminateJobObject($Job, 1)) {
                    throw 'Could not terminate fixture Job Object processes'
                }
                $timer = [Diagnostics.Stopwatch]::StartNew()
                while ((Get-FixtureActiveProcessCount $Job) -gt 0) {
                    if ($timer.ElapsedMilliseconds -ge 5000) { throw 'Fixture Job Object processes did not exit within 5 seconds' }
                    [Threading.Thread]::Sleep(50)
                }
            }
        } finally {
            if (-not $fixtureNative::CloseHandle($Job)) { throw 'Could not close fixture Job Object' }
        }
    }

    $childScript = Join-Path $tempRoot 'child.ps1'
    $childSource = @'
class JobLimit {
    static [void] Apply([uint64]$bytes) {
        [IO.File]::WriteAllText($env:TEST_APPLY, $bytes.ToString())
        if ($env:TEST_SETUP -eq 'apply') { throw 'synthetic Job Object failure' }
    }
    static [double] PeakGB() {
        if ($env:TEST_SETUP -eq 'query') { throw 'synthetic peak query failure' }
        return 0
    }
}
$handshakeTimer = [Diagnostics.Stopwatch]::StartNew()
while (-not [IO.File]::Exists($env:TEST_READY)) {
    if ($handshakeTimer.ElapsedMilliseconds -ge 10000) {
        [Console]::Error.WriteLine('Fixture Job Object handshake timed out')
        exit 96
    }
    [Threading.Thread]::Sleep(50)
}
[psobject].Assembly.GetType('System.Management.Automation.TypeAccelerators')::Add('JobLimit', [JobLimit])

function Add-Type {
    [CmdletBinding()]
    param([string]$TypeDefinition)
    [IO.File]::WriteAllText($env:TEST_ADD_TYPE, 'called')
    if ($env:TEST_SETUP -eq 'nonterminating') {
        $record = [Management.Automation.ErrorRecord]::new(
            [InvalidOperationException]::new('synthetic Add-Type error'),
            'SyntheticAddTypeError', [Management.Automation.ErrorCategory]::InvalidOperation, $null)
        $PSCmdlet.WriteError($record)
    }
    if ($env:TEST_SETUP -eq 'terminating') {
        throw 'synthetic terminating Add-Type error'
    }
}

$global:LASTEXITCODE = 0
try {
    $cargoArgs = @('-NoProfile', '-NonInteractive', '-File', $env:TEST_FAKE_CARGO,
        '--manifest-path', 'C:\synthetic folder\Cargo.toml', '--', 'value with spaces')
    & $env:TEST_WRAPPER @cargoArgs
    exit $LASTEXITCODE
} catch {
    [Console]::Error.WriteLine($_.ToString())
    exit 98
}
'@
    [IO.File]::WriteAllText($childScript, $childSource, [Text.UTF8Encoding]::new($false))

    function Invoke-Case {
        param(
            [string]$Name,
            [string]$Cap,
            [string]$Setup = 'ok',
            [string]$Cargo = 'mock',
            [int]$CargoExit = 0
        )

        $caseDir = Join-Path $tempRoot $Name
        [IO.Directory]::CreateDirectory($caseDir) | Out-Null
        $info = [Diagnostics.ProcessStartInfo]::new()
        $info.FileName = $powerShell
        $info.Arguments = '-NoProfile -NonInteractive -File "' + $childScript + '"'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $info.WorkingDirectory = $caseDir
        $info.EnvironmentVariables['PATH'] = $caseDir
        $info.EnvironmentVariables['PSModulePath'] = Join-Path (Split-Path -Parent $powerShell) 'Modules'
        $info.EnvironmentVariables.Remove('CHASM_CARGO_GB')
        if ($null -ne $Cap) { $info.EnvironmentVariables['CHASM_CARGO_GB'] = $Cap }
        $info.EnvironmentVariables['TEST_WRAPPER'] = $wrapperCopies[$Cargo]
        $info.EnvironmentVariables['TEST_SETUP'] = $Setup
        $info.EnvironmentVariables['TEST_FAKE_CARGO'] = $fakeCargo
        $info.EnvironmentVariables['TEST_CARGO_EXIT'] = [string]$CargoExit
        $info.EnvironmentVariables['TEST_ADD_TYPE'] = Join-Path $caseDir 'add-type.txt'
        $info.EnvironmentVariables['TEST_APPLY'] = Join-Path $caseDir 'apply.txt'
        $info.EnvironmentVariables['TEST_CARGO_CALL'] = Join-Path $caseDir 'cargo.json'
        $info.EnvironmentVariables['TEST_READY'] = Join-Path $caseDir 'job-assigned'

        $process = [Diagnostics.Process]::new()
        $process.StartInfo = $info
        $job = [IntPtr]::Zero
        $started = $false
        $assigned = $false
        try {
            $job = New-FixtureJob
            if (-not $process.Start()) { throw 'Could not start child PowerShell' }
            $started = $true
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            if (-not $fixtureNative::AssignProcessToJobObject($job, $process.Handle)) {
                throw "$Name child could not be assigned to its fixture Job Object"
            }
            $assigned = $true
            [IO.File]::WriteAllText($info.EnvironmentVariables['TEST_READY'], 'assigned')
            if (-not $process.WaitForExit(15000)) {
                throw "$Name child timed out after 15 seconds"
            }
            if (-not [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($stdout, $stderr), 5000)) {
                throw "$Name output streams did not close within 5 seconds"
            }
            [pscustomobject]@{
                ExitCode = $process.ExitCode
                Stdout = $stdout.Result
                Stderr = $stderr.Result
                AddTypePath = $info.EnvironmentVariables['TEST_ADD_TYPE']
                ApplyPath = $info.EnvironmentVariables['TEST_APPLY']
                CargoPath = $info.EnvironmentVariables['TEST_CARGO_CALL']
            }
        } finally {
            try {
                if ($job -ne [IntPtr]::Zero) { Stop-FixtureJob $job }
            } finally {
                try {
                    if ($started -and -not $assigned -and -not $process.HasExited) {
                        $process.Kill()
                    }
                    if ($started -and -not $process.WaitForExit(12000)) {
                        throw "$Name child did not exit within 12 seconds of fixture cleanup"
                    }
                } finally {
                    $process.Dispose()
                }
            }
        }
    }

    function Assert-Case {
        param([bool]$Condition, [string]$Message, $Result)
        if (-not $Condition) {
            $failures.Add("$Message (exit $($Result.ExitCode); stdout: $($Result.Stdout); stderr: $($Result.Stderr))")
        }
    }

    $expectedArgs = @('--manifest-path', 'C:\synthetic folder\Cargo.toml', '--', 'value with spaces')
    foreach ($exitCode in @(0, 37)) {
        $result = Invoke-Case -Name "cargo-$exitCode" -CargoExit $exitCode
        Assert-Case ($result.ExitCode -eq $exitCode) "cargo exit $exitCode must be propagated" $result
        Assert-Case (Test-Path -LiteralPath $result.AddTypePath) 'Add-Type must be called' $result
        Assert-Case (Test-Path -LiteralPath $result.ApplyPath) 'job limit must be applied' $result
        if (Test-Path -LiteralPath $result.ApplyPath) {
            $bytes = [IO.File]::ReadAllText($result.ApplyPath)
            Assert-Case ($bytes -ceq '25769803776') 'default limit must be 24 GiB' $result
        }
        Assert-Case (Test-Path -LiteralPath $result.CargoPath) 'mock cargo must be called' $result
        if (Test-Path -LiteralPath $result.CargoPath) {
            $actualArgs = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($result.CargoPath))
            $same = $actualArgs.Count -eq $expectedArgs.Count
            if ($same) {
                for ($i = 0; $i -lt $expectedArgs.Count; $i++) {
                    if ($actualArgs[$i] -cne $expectedArgs[$i]) { $same = $false; break }
                }
            }
            $observed = [IO.File]::ReadAllText($result.CargoPath)
            Assert-Case $same "arguments with spaces must reach the native cargo stand-in unchanged; observed: $observed" $result
        }
    }

    $result = Invoke-Case -Name 'lower-cap' -Cap '12.5'
    Assert-Case ($result.ExitCode -eq 0) 'a smaller valid cap must succeed' $result
    Assert-Case (Test-Path -LiteralPath $result.ApplyPath) 'a smaller cap must reach job setup' $result
    if (Test-Path -LiteralPath $result.ApplyPath) {
        Assert-Case ([IO.File]::ReadAllText($result.ApplyPath) -ceq '13421772800') 'the smaller cap must be applied in bytes' $result
    }

    foreach ($mode in @('nonterminating', 'terminating', 'apply')) {
        $result = Invoke-Case -Name "setup-$mode" -Setup $mode
        Assert-Case (Test-Path -LiteralPath $result.AddTypePath) "$mode setup error must be exercised" $result
        if ($mode -eq 'apply') { Assert-Case (Test-Path -LiteralPath $result.ApplyPath) 'job assignment failure must be exercised' $result }
        Assert-Case ($result.ExitCode -ne 0) "$mode setup error must fail" $result
        Assert-Case (-not (Test-Path -LiteralPath $result.CargoPath)) "$mode setup error must not launch cargo" $result
    }

    $result = Invoke-Case -Name 'query-failure' -Setup 'query' -CargoExit 37
    Assert-Case ($result.ExitCode -eq 37) 'peak query failure must not hide cargo exit code' $result
    Assert-Case (Test-Path -LiteralPath $result.CargoPath) 'query failure must occur after cargo runs' $result
    Assert-Case ($result.Stderr -match 'peak memory unavailable') 'query failure must be reported' $result

    $result = Invoke-Case -Name 'missing-cargo' -Cargo 'missing'
    Assert-Case ($result.ExitCode -ne 0) 'missing cargo must fail' $result
    Assert-Case (-not (Test-Path -LiteralPath $result.CargoPath)) 'missing cargo must not launch cargo' $result

    $invalidCaps = @('0', '-1', '25', 'NaN', 'Infinity', '1e309', '0.0000000001', 'not-a-number')
    for ($i = 0; $i -lt $invalidCaps.Count; $i++) {
        $result = Invoke-Case -Name "invalid-$i" -Cap $invalidCaps[$i]
        Assert-Case ($result.ExitCode -ne 0) "invalid cap '$($invalidCaps[$i])' must fail" $result
        Assert-Case (-not (Test-Path -LiteralPath $result.CargoPath)) "invalid cap '$($invalidCaps[$i])' must not launch cargo" $result
    }

    $readme = [IO.File]::ReadAllText((Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\DEVELOPMENT.md'))
    $section = $readme.IndexOf('In Windows PowerShell 5.1', [StringComparison]::Ordinal)
    if ($section -lt 0) {
        $failures.Add('PowerShell build instructions were not found in docs/DEVELOPMENT.md')
    } else {
        $block = [regex]::Match($readme.Substring($section), '(?s)```powershell\r?\n(.*?)\r?\n```')
        if (-not $block.Success) {
            $failures.Add('PowerShell build block was not found in docs/DEVELOPMENT.md')
        } else {
            $parseErrors = $null
            [System.Management.Automation.Language.Parser]::ParseInput($block.Groups[1].Value, [ref]$null, [ref]$parseErrors) | Out-Null
            if ($parseErrors.Count -gt 0) { $failures.Add('PowerShell build block does not parse on Windows PowerShell') }
        }
    }

    if ($failures.Count -gt 0) {
        foreach ($failure in $failures) { [Console]::Error.WriteLine("FAIL: $failure") }
        exit 1
    }
    Write-Output 'PASS: synthetic cargo-limited checks'
} finally {
    if (Test-Path -LiteralPath $tempRoot) {
        Remove-Item -LiteralPath $tempRoot -Recurse -Force
    }
}
