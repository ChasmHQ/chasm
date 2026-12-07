param(
    [string]$WrapperPath = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) '.review-scripts\cargo-limited.ps1')
)

$ErrorActionPreference = 'Stop'
$powerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
# Python is a test fixture executable, not an application runtime dependency.
$python = Join-Path (Split-Path -Parent $PSScriptRoot) 'debugger\.venv\Scripts\python.exe'
foreach ($path in @($WrapperPath, $powerShell, $python)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw 'A required wrapper, Windows PowerShell, or test Python executable is missing.'
    }
}

$oldLine = '    $cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1'
$newLine = '    $cargoCommand = Microsoft.PowerShell.Core\Get-Command $env:TEST_NATIVE_PYTHON -CommandType Application -ErrorAction Stop | Select-Object -First 1'
$source = [IO.File]::ReadAllText((Resolve-Path -LiteralPath $WrapperPath).ProviderPath)
$pattern = '(?m)^' + [regex]::Escape($oldLine) + '\r?$'
$matches = [regex]::Matches($source, $pattern)
if ($matches.Count -ne 1) {
    throw 'Expected exactly one Cargo application resolution line in the wrapper.'
}
$source = $source.Remove($matches[0].Index, $oldLine.Length).Insert($matches[0].Index, $newLine)

# Closing the outer job terminates only this test's child process tree on timeout.
if (-not ('CargoNativeTestJob' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class CargoNativeTestJob {
    [StructLayout(LayoutKind.Sequential)]
    struct Basic {
        public long PerProcessUserTimeLimit, PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize, MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct IoCounters { public ulong a, b, c, d, e, f; }
    [StructLayout(LayoutKind.Sequential)]
    struct Extended {
        public Basic BasicLimitInformation;
        public IoCounters IoInfo;
        public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcessMemoryUsed, PeakJobMemoryUsed;
    }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateJobObject(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetInformationJobObject(IntPtr job, int infoClass, ref Extended info, uint length);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);
    public static IntPtr Create() {
        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        var info = new Extended();
        info.BasicLimitInformation.LimitFlags = 0x2000;
        if (!SetInformationJobObject(job, 9, ref info, (uint)Marshal.SizeOf(typeof(Extended)))) {
            int error = Marshal.GetLastWin32Error();
            CloseHandle(job);
            throw new Win32Exception(error);
        }
        return job;
    }
    public static void Assign(IntPtr job, IntPtr process) {
        if (!AssignProcessToJobObject(job, process)) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    public static void Close(IntPtr job) {
        if (job != IntPtr.Zero && !CloseHandle(job)) throw new Win32Exception(Marshal.GetLastWin32Error());
    }
}
'@
}

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ('cargo-native-test-' + [guid]::NewGuid().ToString('N'))
if (Test-Path -LiteralPath $tempRoot) { throw 'The test temporary directory already exists.' }
[IO.Directory]::CreateDirectory($tempRoot) | Out-Null
$wrapperCopy = Join-Path $tempRoot 'wrapper.ps1'
$childScript = Join-Path $tempRoot 'child.ps1'
$ownedFiles = [Collections.Generic.List[string]]::new()

function Write-NewTestFile([string]$Path, [string]$Text) {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    $ownedFiles.Add($Path)
    try {
        $writer = [IO.StreamWriter]::new($stream, [Text.UTF8Encoding]::new($false))
        try { $writer.Write($Text) } finally { $writer.Dispose() }
    } finally { $stream.Dispose() }
}

try {
    Write-NewTestFile $wrapperCopy $source
    $childSource = @'
$ErrorActionPreference = 'Stop'
$deadline = [DateTime]::UtcNow.AddSeconds(20)
while (-not [IO.File]::Exists($env:TEST_NATIVE_READY)) {
    if ([DateTime]::UtcNow -ge $deadline) { exit 97 }
    Start-Sleep -Milliseconds 50
}
$ErrorActionPreference = 'Continue'
$parts = @('', 'ascii', 'a b', "`t", '\', '"')
$values = [Collections.Generic.List[string]]::new()
foreach ($a in $parts) {
    foreach ($b in $parts) {
        foreach ($c in $parts) { $values.Add($a + $b + $c) }
    }
}
$program = "import json, os, sys; f = open(os.environ['TEST_NATIVE_RECORD'], 'x', encoding='utf-8'); json.dump(sys.argv[1:], f); f.close(); sys.exit(89) if sys.stdin.readline() != 'NATIVE_STDIN_MARKER\n' else None; print('NATIVE_STDOUT_MARKER', flush=True); print('NATIVE_STDERR_MARKER', file=sys.stderr, flush=True); sys.exit(int(os.environ['TEST_NATIVE_EXIT']))"
$forward = @('-I', '-B', '-c', $program) + $values.ToArray()
& $env:TEST_NATIVE_WRAPPER @forward
exit $LASTEXITCODE
'@
    Write-NewTestFile $childScript $childSource

    $parts = @('', 'ascii', 'a b', "`t", '\', '"')
    $expected = [Collections.Generic.List[string]]::new()
    foreach ($a in $parts) {
        foreach ($b in $parts) {
            foreach ($c in $parts) { $expected.Add($a + $b + $c) }
        }
    }
    if ($expected.Count -ne 216) { throw 'The synthetic argument matrix must contain 216 values.' }

    foreach ($expectedExit in @(0, 37)) {
        $ready = Join-Path $tempRoot "ready-$expectedExit"
        $record = Join-Path $tempRoot "record-$expectedExit.json"
        $ownedFiles.Add($record)
        $info = [Diagnostics.ProcessStartInfo]::new()
        $info.FileName = $powerShell
        $info.Arguments = '-NoProfile -NonInteractive -File "' + $childScript + '"'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $info.WorkingDirectory = $tempRoot
        $info.EnvironmentVariables.Remove('CHASM_CARGO_GB')
        $info.EnvironmentVariables['TEST_NATIVE_PYTHON'] = $python
        $info.EnvironmentVariables['TEST_NATIVE_WRAPPER'] = $wrapperCopy
        $info.EnvironmentVariables['TEST_NATIVE_READY'] = $ready
        $info.EnvironmentVariables['TEST_NATIVE_RECORD'] = $record
        $info.EnvironmentVariables['TEST_NATIVE_EXIT'] = [string]$expectedExit

        $process = [Diagnostics.Process]::new()
        $process.StartInfo = $info
        $job = [IntPtr]::Zero
        $started = $false
        $assigned = $false
        try {
            $job = [CargoNativeTestJob]::Create()
            if (-not $process.Start()) { throw 'Could not start the test child.' }
            $started = $true
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            [CargoNativeTestJob]::Assign($job, $process.Handle)
            $assigned = $true
            Write-NewTestFile $ready 'ready'
            $process.StandardInput.WriteLine('NATIVE_STDIN_MARKER')
            $process.StandardInput.Close()
            if (-not $process.WaitForExit(30000)) { throw 'Test child timed out after 30 seconds.' }
            if (-not [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($stdout, $stderr), 5000)) {
                throw 'Test child output streams did not close within 5 seconds.'
            }
            if ($process.ExitCode -ne $expectedExit) { throw "Native exit code was not propagated for case $expectedExit." }
            if (-not $stdout.Result.Contains('NATIVE_STDOUT_MARKER')) { throw "Native stdout marker missing for case $expectedExit." }
            if (-not $stderr.Result.Contains('NATIVE_STDERR_MARKER')) { throw "Native stderr marker missing for case $expectedExit." }
            if (-not $stdout.Result.Contains('cargo-limited: peak memory')) { throw "Real Job Object peak report missing for case $expectedExit." }
            if (-not [IO.File]::Exists($record)) { throw "Native argument record missing for case $expectedExit." }
            $actual = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($record))
            if ($actual.Count -ne $expected.Count) { throw "Native argument count differs for case $expectedExit." }
            for ($i = 0; $i -lt $expected.Count; $i++) {
                if ($actual[$i] -cne $expected[$i]) { throw "Native argument differs at index $i for case $expectedExit." }
            }
        } finally {
            if ($job -ne [IntPtr]::Zero) { [CargoNativeTestJob]::Close($job) }
            if ($started) {
                if (-not $assigned -and -not $process.HasExited) { $process.Kill() }
                if (-not $process.WaitForExit(5000)) { [Console]::Error.WriteLine('Test child did not exit within 5 seconds of cleanup.') }
            }
            $process.Dispose()
        }
    }
    Write-Output 'PASS: native argument matrix, exit codes, and output streams'
} finally {
    foreach ($path in $ownedFiles) {
        if ([IO.File]::Exists($path)) { [IO.File]::Delete($path) }
    }
    if ([IO.Directory]::Exists($tempRoot)) { [IO.Directory]::Delete($tempRoot, $false) }
}
