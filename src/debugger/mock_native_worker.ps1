param([string] $pipe, [Alias('parent-pid')][string] $parent_pid)

if ($pipe -notmatch '^\\\\\.\\pipe\\chasm-debugger-[0-9a-f]{32}$' -or $parent_pid -notmatch '^[0-9]+$' -or $args.Count -ne 0) {
    exit 2
}

$executable = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = $executable
$start.Arguments = '-NoProfile -ExecutionPolicy Bypass -Command "Start-Sleep -Seconds 30"'
$start.UseShellExecute = $false
$child = [System.Diagnostics.Process]::Start($start)
if ($null -eq $child) { exit 3 }
try {
    $name = $pipe.Substring('\\.\pipe\'.Length)
    $connection = New-Object System.IO.Pipes.NamedPipeClientStream('.', $name, [System.IO.Pipes.PipeDirection]::InOut)
    try {
        $connection.Connect(5000)
        $payload = [System.Text.Encoding]::UTF8.GetBytes("$($child.Id)`n")
        $connection.Write($payload, 0, $payload.Length)
        $connection.Flush()
        Start-Sleep -Seconds 30
    } finally {
        $connection.Dispose()
    }
} finally {
    if (-not $child.HasExited) {
        $child.Kill()
        $child.WaitForExit()
    }
    $child.Dispose()
}
