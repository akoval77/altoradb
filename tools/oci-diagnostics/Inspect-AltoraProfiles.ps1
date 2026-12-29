# Windows PowerShell 5.1 x86. Read-only towards PL/SQL Developer.
$ErrorActionPreference='Stop'
$lines=New-Object 'System.Collections.Generic.List[string]'
$lines.Add('ALT-10 inventory 1 | NO LAUNCH | historical hints only')
$ide='PLSQL Developer 15'
$program=Join-Path ${env:ProgramFiles(x86)} $ide
$probe='altora_oci_probe\.dll'
$run='^AltoraP0[0-9a-f]{12}$'

function Get-Selection([string]$value) {
    if ($value -match "AltoraP0[0-9a-f]{12}[\\/]bin[\\/]$probe") {return 'per-run'}
    if ($value -match "altoradb-oci-p0-[0-9.]+-windows-x86[\\/]$probe") {return 'bundle'}
    if ($value -match $probe) {return 'other-probe'}
    if ($value -match '\boci\.dll\b') {return 'oracle'}
    if (!$value.Trim().Trim('"')) {return 'blank'}
    return 'unknown'
}

function Read-Settings($file) {
    if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint -or $file.Length -gt 4MB) {throw 'unsafe'}
    # ASCII markers also survive UTF-16LE and ANSI. Never emit the input text.
    $buf=[IO.File]::ReadAllBytes($file.FullName)
    $offset=0
    if ($buf.Length -ge 3 -and $buf[0] -eq 239 -and $buf[1] -eq 187 -and $buf[2] -eq 191) {$offset=3}
    elseif ($buf.Length -ge 2 -and (($buf[0] -eq 255 -and $buf[1] -eq 254) -or
                                   ($buf[0] -eq 254 -and $buf[1] -eq 255))) {$offset=2}
    [Text.Encoding]::ASCII.GetString($buf,$offset,($buf.Length-$offset)).Replace([string][char]0,'')
}

function Inspect-Folder($scope,$dir,$depth) {
    try {
        $folder=Get-Item -LiteralPath $dir -Force
        if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) {throw 'link'}
        foreach ($f in Get-ChildItem -LiteralPath $folder.FullName -Force) {
            if ($f.PSIsContainer) {
                if ($depth -gt 0) {Inspect-Folder $scope $f.FullName ($depth-1)}
                continue
            }
            if ($f.Extension -notin '.ini','.prefs','.xml','.txt','.cfg','.bak') {continue}
            $kind='other'
            if ($f.Name -ieq 'default.ini') {$kind='default.ini'}
            elseif ($f.Name -ieq 'user.prefs') {$kind='user.prefs'}
            elseif ($f.Extension -ieq '.bak') {$kind='backup'}
            try {
                $raw=Read-Settings $f
                $matchesOCI=[regex]::Matches($raw,'(?im)^[ \t]*(OCI[ _-]?(?:Library|DLL|Lib)?)[ \t]*=([^\r\n]*)')
                foreach ($m in $matchesOCI) {
                    $state=Get-Selection $m.Groups[2].Value
                    $key=$m.Groups[1].Value.ToLowerInvariant() -replace '[ _-]',''
                    $lines.Add("$scope $kind $state key=$key")
                }
                if ($raw -match $probe -and !($matchesOCI | Where-Object {$_.Value -match $probe})) {
                    $lines.Add("$scope $kind $(Get-Selection $raw) unclassified-reference")
                } elseif (!$matchesOCI.Count) {$lines.Add("$scope $kind no-recognized-key")}
            } catch {$lines.Add("$scope $kind unreadable")}
        }
    } catch {$lines.Add("$scope missing-or-unreadable")}
}

Inspect-Folder personal (Join-Path $env:APPDATA "$ide/Preferences") 1
Inspect-Folder installed (Join-Path $program 'Preferences') 1
Inspect-Folder virtual (Join-Path $env:LOCALAPPDATA "VirtualStore/Program Files (x86)/$ide/Preferences") 1
try {
    $params=Read-Settings (Get-Item -LiteralPath (Join-Path $program 'params.ini'))
    foreach ($name in 'registry','prefpath','defaultprefpath','oraclehome','userid','commandfile') {
        if ($params -match "(?im)^[ \t]*$name[ \t]*=") {$lines.Add("params $name")}
    }
} catch {$lines.Add('params missing-or-unreadable')}

$count=0
try {
    foreach ($d in Get-ChildItem -LiteralPath $env:TEMP -Directory -Filter 'AltoraP0*') {
        if ($d.Name -notmatch $run -or ($d.Attributes -band [IO.FileAttributes]::ReparsePoint)) {continue}
        if (++$count -gt 100) {$lines.Add('temp truncated'); break}
        Inspect-Folder temp (Join-Path $d.FullName 'Preferences') 1
    }
} catch {$lines.Add('temp unreadable')}
$lines.Add("tempProfiles=$count")

# Only count matching keys and inspect explicitly named OCI fields. Skip history/logon.
if ($env:OS -eq 'Windows_NT') {
    $rk=$null
    $root='Software\Allround Automations\PL/SQL Developer 15'
    try {
        # PL/SQL contains a literal slash. Use the native registry key name.
        $rk=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($root,$false)
        if (!$rk) {throw 'missing'}
        $names=@($rk.GetSubKeyNames() | Where-Object {$_ -match $run})
        $lines.Add("registry testBranches=$($names.Count)")
        foreach ($name in @('','Preferences','Settings')+$names) {
            $key=if (!$name) {$rk} else {$rk.OpenSubKey($name,$false)}
            if (!$key) {continue}
            try {
                $scope=if ($name -match $run) {'test'} else {'normal'}
                foreach ($v in 'OCI','OCI Library','OCILibrary','OCIDLL') {
                    $val=$key.GetValue($v,$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                    if ($null -ne $val) {$lines.Add("registry $scope $(Get-Selection $val)")}
                }
            } finally {if ($name) {$key.Close()}}
        }
    } catch {$lines.Add('registry missing-or-unreadable')}
    finally {if ($rk) {$rk.Close()}}
}
$lines.Add('End of inventory | no isolation verdict')
$filename='ALT-10-'+[guid]::NewGuid().ToString('N')+'.txt'
$stream=[IO.File]::Open((Join-Path $PSScriptRoot $filename),[IO.FileMode]::CreateNew,[IO.FileAccess]::Write)
try {
    $bytes=[Text.Encoding]::ASCII.GetBytes(($lines -join [Environment]::NewLine))
    $stream.Write($bytes,0,$bytes.Length)
} finally {$stream.Dispose()}
Write-Host "Saved $filename | NO LAUNCH"
