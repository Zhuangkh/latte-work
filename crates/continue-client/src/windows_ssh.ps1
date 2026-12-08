$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
function ValidExe([string]$p) {
    if ($p -notmatch '^[A-Za-z]:[\\/]' -or $p -notmatch '\.exe$' -or $p.Length -gt 4096) { return $false }
    foreach ($part in ($p.Substring(3) -split '[\\/]')) {
        if (!$part -or $part -match '[:"<>|?*\x00-\x1f]|[ .]$|^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\.|$)') { return $false }
    }
    return [IO.File]::Exists($p)
}
try {
    $exe=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__BINARY_BASE64__'))
    if (!$exe) {
        $name='latte-continue-server.exe'
        foreach ($dir in 'Programs\Continue','Programs\Latte Work','latte-work\bin') {
            $p=[IO.Path]::Combine($env:LOCALAPPDATA,$dir,$name)
            if (ValidExe $p) { $exe=$p; break }
        }
        if (!$exe) {
            $where=[IO.Path]::Combine([Environment]::SystemDirectory,'where.exe')
            $paths=& { $ErrorActionPreference='Continue'; & $where '$PATH:latte-continue-server.exe' 2>$null }
            foreach ($p in $paths) {
                if (ValidExe $p) { $exe=$p; break }
            }
        }
    }
    if (!(ValidExe $exe)) { throw 'Server executable not found' }
    $s=New-Object System.Diagnostics.ProcessStartInfo
    $s.FileName=$exe
    $s.Arguments='connect-existing'
    $s.UseShellExecute=$false
    $p=[System.Diagnostics.Process]::Start($s)
    $p.WaitForExit()
    exit $p.ExitCode
} catch {
    [Console]::Out.WriteLine('{"kind":"error","code":"server_start_failed","message":"Windows Server unavailable. Check its executable path and run latte-continue-server.exe daemon install and daemon start in the remote user session."}')
    exit 1
}
