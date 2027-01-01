# Windows PowerShell x86. Suite uses synthetic loopback input for the refusal test only.
param([switch]$Suite,[switch]$Lifecycle,[switch]$Sql,[switch]$InspectBlocks)
if ($InspectBlocks -and !$Sql) {throw 'Use -Lifecycle -Sql with -InspectBlocks.'}
# @LOCAL_BLOCK_VIEW@
$script:blockView=$null
if ($Sql -and !$Lifecycle) {throw 'Use -Lifecycle -Sql for the local SQL check.'}
if ($Suite -and $Lifecycle) {throw 'Select either Suite or Lifecycle.'}
$ErrorActionPreference='Stop'
$tag='AltoraP0'+[guid]::NewGuid().ToString('N').Substring(0,12)
$prefix=if ($Sql) {'ALT-6-session-'} elseif ($Lifecycle) {'ALT-11-session-'} elseif ($Suite) {'ALT-10-suite-'} else {'ALT-10-control-'}
$report=Join-Path $PSScriptRoot ($prefix+[guid]::NewGuid().ToString('N')+'.txt')
[IO.File]::Open($report,'CreateNew','Write').Dispose()
function Note([string]$message) {
    [IO.File]::AppendAllText($report,$message+[Environment]::NewLine,[Text.Encoding]::ASCII)
    Write-Host $message
}
$hash='@DLL_SHA256@'
$dllName='altora_oci_probe.dll'
$ideName='PLSQL Developer 15'
$locks=New-Object 'System.Collections.Generic.List[System.IO.FileStream]'
function Assert-LocalItem($item) {
    if (!$item -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {throw 'link'}
}
function Digest([string]$path) {
    (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash
}
function Read-Small([string]$path) {
    $file=Get-Item -LiteralPath $path -Force
    Assert-LocalItem $file
    if ($file.Length -gt 4MB) {throw 'file size'}
    ,([IO.File]::ReadAllBytes($file.FullName))
}
function Flat([byte[]]$bytes) {
    [Text.Encoding]::ASCII.GetString($bytes).Replace([string][char]0,'') -replace '^\?{2,3}',''
}
function Host-Info {
    $v=$PSVersionTable.PSVersion
    [pscustomobject]@{Windows=($env:OS -eq 'Windows_NT');Bits=([IntPtr]::Size*8);Major=$v.Major;Minor=$v.Minor}
}
function Is-Elevated {
    $me=[Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}
function Valid-TempPath {
    $env:TEMP -match '^[A-Za-z]:\\' -and $env:TEMP -notmatch '["\r\n]' -and
        (Test-Path -LiteralPath $env:TEMP -PathType Container)
}
function Get-IdeVersion {
    if (Test-Path -LiteralPath $ide -PathType Leaf) {
        (Get-Item -LiteralPath $ide).VersionInfo.FileVersion
    }
}
function Check-Host {
    $script:phase='preflight shell'
    $os=Host-Info
    Note "CHECK PowerShell $($os.Major).$($os.Minor) | bits=$($os.Bits)"
    if (!$os.Windows -or $os.Bits -ne 32 -or $os.Major -ne 5 -or $os.Minor -ne 1) {throw 'WRONG_SHELL'}
    $script:phase='preflight privileges'
    if (Is-Elevated) {throw 'ELEVATED'}
    Note 'CHECK non-elevated'
    $script:phase='preflight TEMP'
    if (!(Valid-TempPath)) {throw 'TEMP_INVALID'}
    $tempItem=Get-Item -LiteralPath $env:TEMP -Force
    if ($tempItem.Attributes -band [IO.FileAttributes]::ReparsePoint) {throw 'TEMP_LINK'}
    Note 'CHECK local TEMP'
    $script:phase='preflight IDE version'
    $version=Get-IdeVersion
    if (!$version) {throw 'IDE_NOT_FOUND'}
    if ($version -notlike '15.0.3.2059*') {throw 'IDE_VERSION'}
    Note 'CHECK IDE 15.0.3.2059'
    $script:phase='preflight running processes'
}
function Current-IDEs {
    Get-Process -Name plsqldev -ErrorAction SilentlyContinue | Where-Object {$_.SessionId -eq $session}
}
function Require-Closed {
    $running=@(Current-IDEs)
    if (!$running.Count) {return}
    Note "CHECK IDE_RUNNING count=$($running.Count)"
    Write-Host 'Save your work and close all PL/SQL Developer windows. No process will be killed.'
    if ((Read-Host 'Type RETRY after closing the IDE, or Enter to stop') -ine 'RETRY') {throw 'IDE_RUNNING'}
    Start-Sleep -Milliseconds 500
    if (@(Current-IDEs).Count) {throw 'IDE_RUNNING'}
    Note 'CHECK IDE closed after retry'
}
function Check-Params {
    $file=Join-Path $install 'params.ini'
    if (Test-Path -LiteralPath $file) {
        $settings=Flat (Read-Small $file)
        if ($settings -match '(?im)^[ \t]*[-/]?(?:DefaultPrefPath|PrefPath|Registry|UserId|CommandFile|OracleHome|OCIDLL|OCILibrary|Logon|Env:)\b' -or
            $settings -match 'altora_oci_probe\.dll') {throw 'override'}
    }
}
function Find-Template {
    # Accept only a previous completed 0.6.0 session report and that run's own private path.
    $list=Get-ChildItem -LiteralPath (Join-Path $builds 'reports') -File -Filter 'P0-Diagnostic-*.txt' | Sort-Object LastWriteTime -Descending
    foreach ($r in $list) {
        if ($r.Name -notmatch '^P0-Diagnostic-(AltoraP0[a-f0-9]{12})\.txt$') {continue}
        $id=$Matches[1]
        $text=Flat (Read-Small $r.FullName)
        if ($text -notmatch 'diagnostic 0\.6\.0 \|' -or
            $text -notmatch 'IDE local \| attachOK=1 serverBound=1 sessionBegin=1 ALT-00002 returned=1' -or
            $text -notmatch 'End of test\s*$') {continue}
        $prior=Join-Path $env:TEMP $id
        $oldPrefs=Join-Path $prior 'Preferences'
        if (!(Test-Path -LiteralPath $oldPrefs)) {continue}
        Assert-LocalItem (Get-Item -LiteralPath $prior)
        Assert-LocalItem (Get-Item -LiteralPath $oldPrefs)
        $oldDll=Join-Path (Join-Path $prior "bin") $dllName
        $found=@()
        $dirs=@(Get-Item -LiteralPath $oldPrefs)+@(Get-ChildItem -LiteralPath $oldPrefs -Directory -Force)
        foreach ($dir in $dirs) {
            Assert-LocalItem $dir
            $file=Join-Path $dir.FullName 'default.ini'
            if (!(Test-Path -LiteralPath $file -PathType Leaf)) {continue}
            [byte[]]$bytes=Read-Small $file
            $flat=Flat $bytes
            if ($flat -notmatch 'altora_oci_probe\.dll') {continue}
            if ([regex]::Matches($flat,'(?i)altora_oci_probe\.dll').Count -ne 1) {throw 'ambiguous'}
            $relative=$dir.FullName.Substring($oldPrefs.Length).TrimStart([char[]]'\/')
            $found+=[pscustomobject]@{Bytes=$bytes;Old=$oldDll;Folder=$relative}
        }
        if ($found.Count -eq 1) {return $found[0]}
    }
    throw 'no unique template'
}
function Prepare-Profile {
    $template=Find-Template
    $script:phase='matching literal path in private default.ini'
    $latin=[Text.Encoding]::GetEncoding(28591)
    $raw=$latin.GetString($template.Bytes)
    $patched=$null
    foreach ($encoding in @([Text.Encoding]::UTF8,[Text.Encoding]::Unicode,[Text.Encoding]::Default)) {
        $needle=$latin.GetString($encoding.GetBytes($template.Old))
        $pos=$raw.IndexOf($needle,[StringComparison]::OrdinalIgnoreCase)
        if ($pos -lt 0) {continue}
        if ($encoding.GetString($encoding.GetBytes($target)) -cne $target) {throw 'encoding'}
        $replacement=$latin.GetString($encoding.GetBytes($target))
        $patched=$raw.Remove($pos,$needle.Length).Insert($pos,$replacement)
        break
    }
    if (!$patched -or $patched -ceq $raw) {throw 'template path'}
    if ($target.Length -ge 250) {throw 'length'}
    $script:phase='creating private copy'
    foreach ($dir in $work,$bin,$prefs,$defaults,$logDir) {
        [void](New-Item -ItemType Directory -Path $dir)
    }
    $dest=$prefs
    if ($template.Folder) {
        $dest=Join-Path $prefs $template.Folder
        [void](New-Item -ItemType Directory -Path $dest)
    }
    [IO.File]::WriteAllBytes((Join-Path $dest 'default.ini'),$latin.GetBytes($patched))
    [IO.File]::Copy($source,$target,$false)
    if ((Digest $target) -ne $hash) {throw 'copy'}
}
function Registry-State {
    $base='Software\Allround Automations\PL/SQL Developer 15'
    $rk=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($base,$false)
    if (!$rk) {throw 'registry'}
    try {
        foreach ($sub in '','Settings','Preferences','Oracle','Oracle\Connection') {
            $key=if (!$sub) {$rk} else {$rk.OpenSubKey($sub,$false)}
            if (!$key) {continue}
            try {
                foreach ($name in $key.GetValueNames()) {
                    if ($name -notmatch '^(?:OCI(?:[ _-]?(?:DLL|Library|Lib))?|Oracle[ _-]?Home|(?:Default)?PrefPath)$') {continue}
                    $v=$key.GetValue($name,$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                    if ($v -isnot [string] -or $v -match 'altora_oci_probe|AltoraP0') {throw 'uncertain registry'}
                    "$sub|$name|$v"
                }
            } finally {if ($sub) {$key.Close()}}
        }
    } finally {$rk.Close()}
}
function Add-ConfigFiles($dir,$depth) {
    $root=Get-Item -LiteralPath $dir -Force
    Assert-LocalItem $root
    foreach ($f in Get-ChildItem -LiteralPath $dir -Force) {
        Assert-LocalItem $f
        if ($f.PSIsContainer) {
            if ($depth -le 0) {throw 'unexpected nesting'}
            Add-ConfigFiles $f.FullName ($depth-1)
        } elseif ($f.Extension -in '.ini','.prefs','.cfg','.xml','.txt') {$f}
    }
}
function Snapshot([switch]$Lock) {
    $files=@(Add-ConfigFiles $personal 2)
    if (!($files | Where-Object {$_.Name -ieq 'default.ini'})) {throw 'no personal settings'}
    $files+=@(Add-ConfigFiles (Join-Path $install 'Preferences') 2)
    if (Test-Path -LiteralPath $virtual) {$files+=@(Add-ConfigFiles $virtual 2)}
    $paramsFile=Join-Path $install 'params.ini'
    if (Test-Path -LiteralPath $paramsFile) {$files+=@(Get-Item -LiteralPath $paramsFile)}
    foreach ($f in $files | Sort-Object FullName) {
        if ($Lock) {$locks.Add([IO.File]::Open($f.FullName,'Open','Read','Read'))}
        if ((Flat (Read-Small $f.FullName)) -match 'altora_oci_probe\.dll') {throw 'unexpected probe reference'}
        $f.FullName+'|'+(Digest $f.FullName)
    }
    Registry-State | Sort-Object
}
function Check-Snapshot {
    $now=@(Snapshot)
    if (Compare-Object -ReferenceObject $before -DifferenceObject $now -CaseSensitive) {throw 'profile changed'}
}
function Get-Client($proc) {
    $p=Get-Process -Id $proc.Id
    if ($p.Path -ine $ide -or $p.SessionId -ne $session) {throw 'wrong IDE'}
    $modules=@($p.Modules | Where-Object {$_.ModuleName -in @('oci.dll',$dllName)})
    if ($modules.Count -ne 1) {throw 'unexpected modules'}
    $modules[0].FileName
}
function Shortcut($label) {
    Require-Closed
    Write-Host "$label - Open your NORMAL shortcut. Leave login open. Do NOT log in."
    if ((Read-Host 'Type Y here if the role selector is visible, otherwise N') -ine 'Y') {throw 'role missing'}
    $running=@(Current-IDEs)
    if ($running.Count -ne 1) {throw 'expected one IDE'}
    $proc=$running[0]
    [void]$proc.Handle
    $client=Get-Client $proc
    if ([IO.Path]::GetFileName($client) -ine 'oci.dll' -or
        (Get-Item -LiteralPath $client).VersionInfo.FileVersion -notlike '11.2.0.1.0*') {throw 'not baseline Oracle'}
    $identity=$client+'|'+(Digest $client)
    Note "$label Oracle 11.2.0.1.0 loaded | role confirmed"
    Write-Host 'Cancel login, then exit the IDE completely. Waiting for exit...'
    $proc.WaitForExit()
    if ($null -ne $proc.ExitCode -and $proc.ExitCode -ne 0) {throw 'exit'}
    $identity
}
function Set-SessionMode($info,[bool]$enabled,[int]$port=0) {
    [void]$info.EnvironmentVariables.Remove('ALTORA_OCI_BLOCK_MAP')
    [void]$info.EnvironmentVariables.Remove('ALTORA_OCI_TEST_PORT')
    [void]$info.EnvironmentVariables.Remove('ALTORA_OCI_PROTOCOL')
    [void]$info.EnvironmentVariables.Remove('ALTORA_OCI_EXTENSIONS')
    if ($port) {
        if (!$enabled -or !$Sql -or $port -lt 1 -or $port -gt 65535) {throw 'invalid port'}
        $info.EnvironmentVariables['ALTORA_OCI_TEST_PORT']=[string]$port
        $info.EnvironmentVariables['ALTORA_OCI_PROTOCOL']='7'
    }
    foreach ($key in 'ALTORA_OCI_LOCAL_ATTACH','ALTORA_OCI_LOCAL_SESSION') {
        if ($enabled) {$info.EnvironmentVariables[$key]='1'}
        else {[void]$info.EnvironmentVariables.Remove($key)}
    }
}
function Invoke-SelfTest {
    $script:phase='lifecycle self-test'
    if ($Sql) {
        $logDir=Join-Path $work 'standalone-events'
        [void](New-Item -ItemType Directory -Path $logDir)
    }
    $exe=Join-Path $bin 'diag-check.exe'
    [IO.File]::Copy((Join-Path $PSScriptRoot 'diag-check.exe'),$exe,$false)
    $guard=[IO.File]::Open($exe,'Open','Read','Read')
    try {
        if ((Digest $exe) -ne '@CHECK_SHA256@') {throw 'integrity'}
        $info=New-Object Diagnostics.ProcessStartInfo
        $info.FileName=$exe
        $info.WorkingDirectory=$bin
        $info.UseShellExecute=$false
        $info.CreateNoWindow=$true
        $info.Arguments='"'+$target+'" lifecycle'
        $info.EnvironmentVariables['ALTORA_OCI_PROBE_DIR']=$logDir
        Set-SessionMode $info $true
        $child=[Diagnostics.Process]::Start($info)
        if (!$child.WaitForExit(30000) -or $child.ExitCode -ne 0) {throw 'self test'}
        $calls=@(Get-Content -LiteralPath (Join-Path $logDir ("p0-"+$child.Id+'.log')))
        foreach ($fn in 'OCISessionBegin','OCISessionEnd','OCIServerDetach') {
            if (@($calls -ceq "CALL $fn mode=0 rc=0").Count -ne 2) {throw 'self test'}
        }
        if (@($calls -clike 'CALL OCIHandleFree type=* rc=0').Count -ne 6) {throw 'self test'}
        foreach ($fn in 'OCIServerVersion','OCIServerRelease') {
            if (@($calls -clike "CALL $fn type=* bytes=* rc=0").Count -ne 2) {throw 'self test'}
        }
        Note 'PASS standalone | 2 logins, 2 version pairs, 2 logouts, 2 detaches, 6 frees'
    } finally {$guard.Dispose()}
}
# Share the build's allowlist with the SQL client trace. Never forward arbitrary log text.
$exports='@EXPORTS@'.Split(' ')
$callPattern='^CALL(?:_VERSION|_ERROR|_STOP|_NULL|_ZERO|_VOID|_NULL_REF)? ([A-Za-z0-9]+)(?: (?:mode|type|extra|record|bytes|custom|wide|attr|code|session|stmt|exec|rows|pos|dtype|kind|obj|func|block|action|routine|binds|features|iters|offset|snap|form|fields|reason|rc)=-?[0-9]{1,10})*$'
$script:idleLine=$null
$reasonNames='@SQL_REASONS@'.Split(' ')
$kindNames='@SQL_KINDS@'.Split(' ')
$objectNames='@SQL_OBJECTS@'.Split(' ')
$blockNames='@SQL_BLOCKS@'.Split(' ')
$actionNames='@SQL_ACTIONS@'.Split(' ')
$routineNames='@SQL_ROUTINES@'.Split(' ')
$functionNames='@SQL_FUNCTIONS@'.Split(' ')

function Lookup-Label($labels,[int]$index) {
    if ($index -ge 0 -and $index -lt $labels.Count) {return $labels[$index]}
    return 'UNKNOWN'
}
$sessionField=if ($Sql) {' session=[1-9][0-9]{0,9}'} else {''}
$beginPattern="^CALL OCISessionBegin mode=0$sessionField rc=0$"
$endPattern="^CALL OCISessionEnd mode=0$sessionField rc=0$"

function New-HelperInfo($name,$checksum,$arguments) {
    $exe=Join-Path $bin $name
    [IO.File]::Copy((Join-Path $PSScriptRoot $name),$exe,$false)
    $locks.Add([IO.File]::Open($exe,'Open','Read','Read'))
    if ((Digest $exe) -ne $checksum) {throw 'integrity'}
    $info=New-Object Diagnostics.ProcessStartInfo
    $info.FileName=$exe
    $info.WorkingDirectory=$bin
    $info.UseShellExecute=$false
    $info.CreateNoWindow=$true
    $info.RedirectStandardOutput=$true
    $info.RedirectStandardError=$true
    $info.Arguments=$arguments
    Set-SessionMode $info $false
    $info
}
function Stop-Helper($child) {
    # Only the original Process returned by Start, never a PID lookup.
    try {
        if (!$child.HasExited) {
            $child.Kill()
            if (!$child.WaitForExit(15000)) {throw 'helper timeout'}
        }
    } finally {$child.Dispose()}
}
function Read-ServerPort($server) {
    $server.BeginErrorReadLine()
    $line=$server.StandardOutput.ReadLineAsync()
    if (!$line.Wait(15000) -or $server.HasExited -or $line.Result -cnotmatch '^READY ([1-9][0-9]{0,4})$' -or
        [int]$Matches[1] -gt 65535) {throw 'server startup'}
    [int]$Matches[1]
}
function Invoke-SqlCheck($port,$client,$checksum,$label) {
    $script:phase="$label self-test"
    $info=New-HelperInfo ($client+'.exe') $checksum ('"'+$target+'"')
    $expected='(?:\A|\n)'+[regex]::Escape("PASS $label")+'(?:\r?\n)?\z'
    # Windows may reuse a PID across the two checks or the IDE.
    $clientDir=Join-Path $work ($client+'-events')
    [void](New-Item -ItemType Directory -Path $clientDir)
    $info.EnvironmentVariables['ALTORA_OCI_PROBE_DIR']=$clientDir
    Set-SessionMode $info $true $port
    $child=[Diagnostics.Process]::Start($info)
    try {
        $child.BeginErrorReadLine()
        $output=$child.StandardOutput.ReadToEndAsync()
        if (!$child.WaitForExit(30000) -or $child.ExitCode -ne 0 -or !$output.Wait(5000) -or
            $output.Result -cnotmatch $expected) {throw 'sql check'}
        $events=Get-Content -LiteralPath (Join-Path $clientDir ("p0-"+$child.Id+'.log'))
        $step=0
        foreach ($event in $events) {
            if ($event -cin 'ATTACH main','DETACH main') {continue}
            if ($event -cnotmatch $callPattern -or $exports -cnotcontains $Matches[1]) {throw 'sql trace'}
            $step++
            Note "$label step $step | $event"
        }
        if (!$step) {throw 'sql trace'}
        Note "PASS $label"
    } finally {Stop-Helper $child}
}
function Report-Session($proc,[switch]$Incomplete) {
    $log=Join-Path $logDir ("p0-"+$proc.Id+'.log')
    # Only fixed-format function identifiers and counters leave this machine.
    $calls=@(Get-Content -LiteralPath $log)
    $begins=@($calls -cmatch $beginPattern).Count
    $ends=@($calls -cmatch $endPattern).Count
    $detaches=@($calls -ceq 'CALL OCIServerDetach mode=0 rc=0').Count
    Note "IDE lifecycle | begin=$begins end=$ends detach=$detaches"
    if (!$begins -and !$Incomplete) {throw 'begin missing'}
    if (!$begins -and !$Sql) {return}
    $seen=$false
    $first=$false
    $failures=0
    $skipped=0
    $versions=0
    $truncated=0
    $reasonCounts=@{}
    $sqlCounts=@{}
    $sequence=0
    $line=0
    foreach ($event in $calls) {
        $line++
        # SQL diagnostics include startup calls even when the first login is blocked.
        if (!$Sql -and !$seen -and $event -cnotmatch $beginPattern) {continue}
        if ($event -cin 'ATTACH main','DETACH main') {continue}
        if ($event -cnotmatch $callPattern -or $exports -cnotcontains $Matches[1]) {
            $skipped++
            continue
        }
        $name=$Matches[1]
        $sequence++
        if ($Sql) {Note "IDE step $sequence | log line=$line | $event"}
        else {Note "IDE step $sequence | $event"}
        if ($Sql -and $name -cin 'OCIStmtPrepare','OCIDefineByPos','OCIStmtExecute','OCIBindByPos','OCIBindByName') {
            $phaseName=if ($null -eq $script:idleLine) {'no-ready'}
                       elseif ($line -le $script:idleLine) {'before-ready'} else {'after-ready'}
            if ($name -ceq 'OCIStmtPrepare' -and
                $event -cmatch ' kind=([0-9]{1,3}) obj=([0-9]{1,3}) func=([0-9]{1,3})(?: block=[0-9]+ action=[0-9]+ routine=[0-9]+ binds=[0-9]+ features=[0-9]+)? reason=([0-9]{1,3}) rc=-?[0-9]+$') {
                $kind=Lookup-Label $kindNames $Matches[1]
                $objectName=Lookup-Label $objectNames $Matches[2]
                $functionName=Lookup-Label $functionNames $Matches[3]
                $resultName=Lookup-Label $reasonNames $Matches[4]
                $sqlCounts["$phaseName $kind $objectName $functionName $resultName"]++
                if ($kind -ceq 'PLSQL' -and
                    $event -cmatch ' stmt=([0-9]+) .* block=([0-9]{1,3}) action=([0-9]{1,3}) routine=([0-9]{1,3}) binds=([0-3]) features=([0-9]{1,4}) ') {
                    $number=$Matches[1]
                    $block=Lookup-Label $blockNames $Matches[2]
                    $action=Lookup-Label $actionNames $Matches[3]
                    $routine=Lookup-Label $routineNames $Matches[4]
                    $binds=$Matches[5]
                    $features=$Matches[6]
                    Note "IDE block | stmt=$number $phaseName $block $action $routine binds=$binds features=$features $resultName"
                }
            }
        }
        if (!$seen -and $event -cmatch $beginPattern) {$seen=$true; continue}
        if ($seen -and !$first) {Note "IDE first after begin | $name"; $first=$true}
        if ($seen -and $name -cin 'OCIServerVersion','OCIServerRelease') {
            if ($event -cmatch '^CALL .* rc=0$') {$versions++}
            if ($event -cmatch '^CALL .* rc=1$') {$truncated++}
        }
        if ($event -cmatch '^(CALL_(ERROR|STOP|NULL|NULL_REF|VOID|ZERO) |CALL .* rc=-)') {
            $failures++
            if ($failures -eq 1) {Note "IDE first unsupported or failed | $name"}
            Note "IDE failure at step $sequence | $name"
            if ($Sql -and $name -cin 'OCIStmtPrepare','OCIDefineByPos','OCIStmtExecute','OCIBindByPos','OCIBindByName' -and
                $event -cmatch ' reason=([0-9]{1,3}) rc=-[0-9]+$') {
                $id=[int]$Matches[1]
                $label=if ($id -gt 0 -and $id -lt $reasonNames.Count) {$reasonNames[$id]} else {'UNKNOWN'}
                $reasonCounts["$phaseName $name $label"]++
            }
            if ($event -cmatch '^CALL OCIAttr(?:Set|Get) type=([0-9]+) attr=([0-9]+)(?: session=[0-9]+ stmt=[0-9]+ exec=[0-9]+ rows=[0-9]+)? rc=-') {
                Note "IDE attribute | type=$($Matches[1]) attr=$($Matches[2])"
            }
        }
    }
    foreach ($group in ($sqlCounts.Keys | Sort-Object)) {
        Note "IDE SQL | $group count=$($sqlCounts[$group])"
    }
    foreach ($reason in ($reasonCounts.Keys | Sort-Object)) {
        Note "IDE reason | $reason count=$($reasonCounts[$reason])"
    }
    Note "IDE versions | complete=$versions truncated=$truncated"
    Note "IDE trace | steps=$sequence failures=$failures skipped=$skipped"
    if ($Incomplete -or !$versions -or $truncated -or $skipped -or $failures -or !$ends -or $begins -ne $ends -or !$detaches) {
        Note 'PARTIAL IDE | inspect version, trace and cleanup'
    } else {Note 'PASS IDE | version returned, balanced session calls and detach'}
    if ($Sql) {Note 'SQL Window | verify results and fetch batches separately'}
}
# DLL opens the log for append on every event. Allow concurrent writers and
# ignore a trailing record until the DLL has written its terminating LF.
function Read-LiveLog($path) {
    $stream=[IO.File]::Open($path,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::ReadWrite)
    try {
        $reader=[IO.StreamReader]::new($stream)
        try {$text=$reader.ReadToEnd()} finally {$reader.Dispose()}
        return $text.Substring(0,$text.LastIndexOf("`n")+1)
    } finally {$stream.Dispose()}
}
function Wait-Session($proc) {
    $log=Join-Path $logDir ("p0-"+$proc.Id+'.log')
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while (!$proc.HasExited -and $timer.Elapsed.TotalSeconds -lt 45) {
        if ((Read-LiveLog $log) -cmatch ('(?m)'+$beginPattern.TrimEnd('$')+'\r?$')) {
            if ($Sql) {
                Write-Host 'Wait for initialization, then open an empty SQL Window in the test IDE. Do not enter credentials.'
                if ((Read-Host 'Type READY when idle, before pasting or running SQL. Press Enter if blocked') -ine 'READY') {
                    throw 'window blocked'
                }
                Assert-OnlyIDE $proc
                if ((Get-Client $proc) -ine $target) {throw 'unexpected module path'}
                if ($server.HasExited) {throw 'server exit'}
                $idle=[regex]::Matches((Read-LiveLog $log),"\n").Count
                $script:idleLine=$idle
                Note "IDE idle | through log line=$idle"
                Write-Host 'Run ALT-7-exact.sql twice. Check the number, date, time and two NULLs against README.'
                Write-Host 'Then run ALT-7-window.sql. Note any error code, [stmt=...] number and stage.'
                Write-Host 'Optional numeric regression: ALT-6-window.sql as described in README.'
                Write-Host 'When finished, close the test IDE manually. Waiting for exit...'
                $proc.WaitForExit()
                if ($proc.ExitCode -ne 0) {throw 'unexpected exit'}
                if ($server.HasExited) {throw 'server exit'}
                return
            }
            Write-Host 'Observe the test IDE for 20 seconds. Do not enter credentials or SQL.'
            [void]$proc.WaitForExit(20000)
            return
        }
        Start-Sleep -Milliseconds 300
    }
    if ($Sql) {throw 'begin missing'}
}
function Start-Probe([int]$port=0) {
    Require-Closed
    $info=New-Object System.Diagnostics.ProcessStartInfo
    $info.UseShellExecute=$false
    $info.FileName=$ide
    $info.WorkingDirectory=$install
    $info.Arguments='NoConnectionList NoLoadDesktop NoPlugins Registry={0} PREFPATH="{1}" DEFAULTPREFPATH="{2}"' -f $tag,$prefs,$defaults
    if (($Suite -and $scenario -eq 'ERROR') -or $Lifecycle) {
        # Fixed synthetic values only. Never pass personal credentials or a live service.
        $info.Arguments+=' UserId=altora/test@127.0.0.1:1/ALTORA_P0'
    }
    $info.EnvironmentVariables['ALTORA_OCI_PROBE_DIR']=$logDir
    Set-SessionMode $info $Lifecycle.IsPresent $port
    if ($InspectBlocks) {$info.EnvironmentVariables['ALTORA_OCI_BLOCK_MAP']=$script:blockView.Name}
    [Diagnostics.Process]::Start($info)
}
function Observe-Probe($proc) {
    $log=Join-Path $logDir ("p0-"+$proc.Id+'.log')
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while (!$proc.HasExited -and $timer.Elapsed.TotalSeconds -lt 60) {
        if ((Test-Path -LiteralPath $log) -and ((Read-LiveLog $log) -cmatch '^ATTACH main\r?\n')) {
            if ((Get-Client $proc) -ine $target) {throw 'unexpected module path'}
            Note 'PROBE exact 0.16.0 DLL loaded | process marker verified'
            return
        }
        Start-Sleep -Milliseconds 250
    }
    throw 'load not confirmed'
}
# The only window operations are a read-only search for fixed role names and WM_CLOSE.
# Never send keys, inspect other input fields, or select a connection.
function Initialize-Windows {
    Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class AltoraWindows {
    private delegate bool Callback(IntPtr w, IntPtr p);
    [DllImport("user32.dll")] static extern bool EnumWindows(Callback cb, IntPtr p);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, Callback cb, IntPtr p);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr w);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern int GetClassName(IntPtr w, StringBuilder name, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr w, uint msg, IntPtr wp, string text,
                                            uint flags, uint ms, out IntPtr result);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern bool PostMessage(IntPtr w, uint msg, IntPtr wp, IntPtr lp);
    static bool Own(IntPtr w, int id) {
        uint pid;
        return GetWindowThreadProcessId(w,out pid)!=0 && pid==id && IsWindowVisible(w) && IsWindowEnabled(w);
    }
    static int Find(IntPtr w, string name) {
        IntPtr result;
        return SendMessageTimeout(w,0x158,new IntPtr(-1),name,2,250,out result)==IntPtr.Zero ? -1 : result.ToInt32();
    }
    public static bool Roles(int id) {
        bool ok=false;
        EnumWindows(delegate(IntPtr top, IntPtr unused) {
            if (Own(top,id)) EnumChildWindows(top,delegate(IntPtr w,IntPtr p) {
                if (!Own(w,id)) return true;
                var s=new StringBuilder(128);
                GetClassName(w,s,128);
                if (s.ToString().IndexOf("ComboBox",StringComparison.OrdinalIgnoreCase)<0) return true;
                int a=Find(w,"Normal"), b=Find(w,"SYSDBA");
                ok=a>=0 && b>=0 && a!=b;
                return !ok;
            },IntPtr.Zero);
            return !ok;
        },IntPtr.Zero);
        return ok;
    }
    public static bool CloseOne(int id) {
        bool sent=false;
        EnumWindows(delegate(IntPtr w, IntPtr unused) {
            if (Own(w,id)) sent=PostMessage(w,0x10,IntPtr.Zero,IntPtr.Zero);
            return !sent;
        },IntPtr.Zero);
        return sent;
    }
}
'@
}
function Find-PlainShortcut {
    # Prefer standard desktop links. A customized shortcut requires human confirmation.
    $shell=New-Object -ComObject WScript.Shell
    foreach ($kind in 'DesktopDirectory','CommonDesktopDirectory','Programs','CommonPrograms') {
        $dir=[Environment]::GetFolderPath($kind)
        if (!$dir -or !(Test-Path -LiteralPath $dir)) {continue}
        $folders=@($dir)
        if ($kind -like '*Programs') {
            $folders+=@(Get-ChildItem -LiteralPath $dir -Directory -Filter '*SQL*Developer*' -ErrorAction SilentlyContinue |
                ForEach-Object {$_.FullName})
        }
        foreach ($folder in $folders) {
            foreach ($link in Get-ChildItem -LiteralPath $folder -Filter '*.lnk' -File -ErrorAction SilentlyContinue) {
                if ($link.Name -notmatch '(?i)PL.*SQL.*Dev|plsqldev') {continue}
                try {
                    $item=$shell.CreateShortcut($link.FullName)
                    if ($item.TargetPath -ieq $ide -and [string]::IsNullOrWhiteSpace($item.Arguments) -and
                        (!$item.WorkingDirectory -or $item.WorkingDirectory.TrimEnd('\') -ieq $install)) {
                        return $link.FullName
                    }
                } catch {continue}
            }
        }
    }
}
function Open-PlainShortcut($path) {
    $info=New-Object Diagnostics.ProcessStartInfo
    $info.FileName=$path
    $info.UseShellExecute=$true
    $info.WorkingDirectory=$install
    [Diagnostics.Process]::Start($info)
}
function Test-Roles($proc) { [AltoraWindows]::Roles($proc.Id) }
function Close-Dialog($proc) { [void][AltoraWindows]::CloseOne($proc.Id) }
function Assert-OnlyIDE($proc) {
    $running=@(Current-IDEs)
    if ($proc.HasExited -or $running.Count -ne 1 -or $running[0].Id -ne $proc.Id -or
        $proc.Path -ine $ide -or $proc.SessionId -ne $session) {throw 'wrong IDE'}
}
function Finish-Window($proc) {
    for ($i=0;$i -lt 6 -and !$proc.HasExited;$i++) {
        if ($proc.WaitForExit(750)) {break}
        Assert-OnlyIDE $proc
        Close-Dialog $proc
        if ($proc.WaitForExit(1400)) {break}
    }
    if (!$proc.HasExited) {
        Write-Host 'Please dismiss the open dialog and exit the IDE without connecting. Waiting...'
        if (!$proc.WaitForExit(120000)) {throw 'window still open'}
    }
    if ($null -ne $proc.ExitCode -and $proc.ExitCode -ne 0) {throw 'unexpected exit'}
}
function Check-Ordinary($label) {
    $script:phase="ordinary shortcut $label"
    Require-Closed
    Check-Params
    $link=Find-PlainShortcut
    if (!$link) {
        Write-Host 'No plain shortcut found. Manual shortcut check follows.'
        return (Shortcut $label)
    }
    Write-Host "$label - starting ordinary shortcut. Do not log in."
    $proc=Open-PlainShortcut $link
    $timer=[Diagnostics.Stopwatch]::StartNew()
    # Some shell links return no Process handle. In this case only observe, never close by PID.
    $owned=($null -ne $proc)
    $client=$null
    while ($timer.Elapsed.TotalSeconds -lt 60) {
        if (!$proc) {
            $running=@(Current-IDEs)
            if ($running.Count -eq 1) {$proc=$running[0]}
        }
        if ($proc) {
            if ($proc.HasExited) {throw 'unexpected exit'}
            try {$client=Get-Client $proc} catch {$client=$null}
            if ($client) {break}
        }
        Start-Sleep -Milliseconds 300
    }
    if (!$client) {throw 'not baseline Oracle'}
    Assert-OnlyIDE $proc
    if ([IO.Path]::GetFileName($client) -ine 'oci.dll' -or
        (Get-Item -LiteralPath $client).VersionInfo.FileVersion -notlike '11.2.0.1.0*') {throw 'not baseline Oracle'}
    $identity=$client+'|'+(Digest $client)
    $timer.Restart()
    $roles=$false
    while (!$proc.HasExited -and $timer.Elapsed.TotalSeconds -lt 6) {
        if (Test-Roles $proc) {$roles=$true; break}
        Start-Sleep -Milliseconds 300
    }
    if ($roles) {Note "$label ordinary shortcut | Oracle 11g | Normal and SYSDBA detected"}
    else {
        if ($proc.HasExited -or (Read-Host 'Check NORMAL login: Normal and SYSDBA visible? Y/N. Do not log in') -ine 'Y') {throw 'role missing'}
        Assert-OnlyIDE $proc
        Note "$label ordinary shortcut | Oracle 11g | roles confirmed by operator"
    }
    if ($owned) {Finish-Window $proc}
    else {
        Write-Host 'Cancel login and exit the ordinary IDE. Waiting...'
        if (!$proc.WaitForExit(120000)) {throw 'window still open'}
    }
    return $identity
}
function Wait-Refusal($proc) {
    $log=Join-Path $logDir ("p0-"+$proc.Id+'.log')
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while ($timer.Elapsed.TotalSeconds -lt 45) {
        $events=Read-LiveLog $log
        if ($events -match '(?m)^CALL OCIServerAttach .*rc=0' -or $events -match 'CALL OCISessionBegin') {throw 'unexpected attach'}
        if ($events -match '(?ms)^CALL OCIServerAttach mode=\d+ rc=-1\r?\n.*?^CALL OCIErrorGet type=2 record=1 bytes=[1-9]\d* rc=0\r?$') {
            Note 'ERROR verified ALT-00001 | attach refused and error text returned'
            return
        }
        if ($proc.HasExited) {break}
        Start-Sleep -Milliseconds 250
    }
    throw 'no refusal'
}
function Interrupt-Probe($proc) {
    # Only the live Process object returned by Start-Probe, never a name/PID lookup.
    if ($scenario -ne 'INTERRUPT' -or ![object]::ReferenceEquals($proc,$test)) {throw 'not owned'}
    if ($proc.WaitForExit(1500)) {throw 'unexpected exit'}
    Assert-OnlyIDE $proc
    if ((Get-Client $proc) -ine $target -or (Digest $target) -ne $hash) {throw 'not owned'}
    $log=Join-Path $logDir ("p0-"+$proc.Id+'.log')
    if ((Read-LiveLog $log) -cnotmatch '^ATTACH main\r?\n' -or $proc.HasExited) {throw 'not owned'}
    # Kill only the original Process handle, without terminating a process tree.
    $proc.Kill()
    if (!$proc.WaitForExit(15000) -or $null -eq $proc.ExitCode -or $proc.ExitCode -eq 0) {throw 'not interrupted'}
    Note 'INTERRUPT verified | only the owned test process was terminated'
}
function Invoke-Case($scenario) {
    Note "START $scenario"
    $tag='AltoraP0'+[guid]::NewGuid().ToString('N').Substring(0,12)
    $work=Join-Path $env:TEMP $tag
    $bin=Join-Path $work 'bin'
    $prefs=Join-Path $work 'Preferences'
    $defaults=Join-Path $work 'Defaults'
    $logDir=Join-Path $work 'events'
    $target=Join-Path $bin $dllName
    $script:phase='previous 0.6.0 profile lookup'
    Prepare-Profile
    $script:phase="guard $scenario"
    $locks=New-Object 'System.Collections.Generic.List[System.IO.FileStream]'
    $before=$null
    $test=$null
    $failure=$null
    $server=$null
    $port=0
    try {
        $before=@(Snapshot -Lock)
        Check-Params
        $locks.Add([IO.File]::Open($target,'Open','Read','Read'))
        if ((Digest $target) -ne $hash) {throw 'integrity'}
        Note "GUARD locked settings=$($locks.Count-1)"
        if ($Lifecycle) {Invoke-SelfTest}
        if ($Sql) {
            $script:phase='local server startup'
            $info=New-HelperInfo 'altorad.exe' '@SERVER_SHA256@' '--port 0'
            $server=[Diagnostics.Process]::Start($info)
            $port=Read-ServerPort $server
            Invoke-SqlCheck $port 'sql-check' '@SQL_SHA256@' 'SQL x86'
            if ($server.HasExited) {throw 'server exit'}
            Invoke-SqlCheck $port 'sql-text' '@SQL_TEXT_SHA256@' 'SQL text x86'
            if ($server.HasExited) {throw 'server exit'}
            Invoke-SqlCheck $port 'sql-v7' '@SQL_V7_SHA256@' 'SQL exact x86'
            if ($server.HasExited) {throw 'server exit'}
        }
        $script:phase="probe $scenario"
        if ($InspectBlocks) {
            $script:phase='local block viewer'
            $script:blockView=New-BlockView
            Write-Host 'Note the stmt numbers from this run. After the final Oracle check select them locally. Do not send SQL.'
            $script:phase="probe $scenario"
        }
        $test=Start-Probe $port
        if ($InspectBlocks) {Set-BlockViewProcess $script:blockView $test.Id}
        Observe-Probe $test
        Assert-OnlyIDE $test
        if ($scenario -eq 'INTERRUPT') {Interrupt-Probe $test}
        else {
            if ($scenario -eq 'ERROR') {Wait-Refusal $test}
            if ($Lifecycle) {Wait-Session $test}
            if (!$Sql) {Finish-Window $test}
        }
    } catch {
        if (!$Lifecycle -or (!$test -and !$server)) {throw}
        $failure=$_
    } finally {
        try {
            if ($test -and !$test.HasExited) {
                Write-Host 'Stop: close the test IDE manually without logging in. Waiting for exit...'
                while (!$test.WaitForExit(120000)) {
                    Write-Host 'Test IDE still open. Settings remain locked. Close the test IDE to continue.'
                }
            }
        } finally {
            try {if ($server) {Stop-Helper $server}}
            finally {foreach ($lock in $locks) {$lock.Dispose()}}
            if ($before -and (($test -and $test.HasExited) -or (!$test -and $server))) {
                $previous=$script:phase
                $script:phase="checking settings $scenario"
                # A STOP stub can exit before module inspection. Keep the original
                # failure and never infer success from an unverified process.
                if ($failure -and $test) {
                    try {Report-Session $test -Incomplete}
                    catch {Note 'IDE trace unavailable after interruption'}
                }
                Check-Snapshot
                Note "UNCHANGED $scenario | monitored files and OCI registry values"
                $script:phase=$previous
            }
        }
    }
    if ($failure) {
        # The snapshot above matched. Only reopen a clean, idle baseline.
        # Preserve the original diagnostic even if the second check fails.
        $failedPhase=$script:phase
        try {
            if ((!$test -or $test.HasExited) -and $before -and !@(Current-IDEs).Count) {
                Check-Params
                if ((Check-Ordinary "AFTER $scenario") -cne $oracle) {throw 'client changed'}
                Note 'AFTER failure | same Oracle path and SHA256'
            } else {Note 'AFTER failure | baseline not checked'}
        } catch {Note 'AFTER failure | ordinary client verification failed'}
        $script:phase=$failedPhase
        throw $failure
    }
    $traceFailure=$null
    if ($Lifecycle) {
        try {Report-Session $test} catch {$traceFailure=$_}
    }
    if ((Check-Ordinary "AFTER $scenario") -cne $oracle) {throw 'client changed'}
    Note "PASS $scenario | same Oracle path and SHA256"
    if ($traceFailure) { $script:phase="IDE session trace"; throw $traceFailure }
    if ($InspectBlocks) {
        $script:phase='local block viewer'
        Show-BlockView $script:blockView $test.Id
    }
}
function Invoke-Suite {
    $script:phase='automation initialization'
    Initialize-Windows
    $script:phase='previous 0.6.0 profile lookup'
    $null=Find-Template
    $script:phase='ordinary profile preflight'
    $null=Snapshot
    $oracle=Check-Ordinary 'BEFORE'
    if ($Lifecycle) {Invoke-Case 'LIFECYCLE'; return}
    foreach ($caseName in 'NORMAL','ERROR','INTERRUPT') {Invoke-Case $caseName}
    Note 'PASS SUITE 3/3 | normal, error, interruption'
}

$phase='preflight'
$success=$false
try {
    if ($Sql) {Note 'ALT-6 | 0.16.0 | local SQL check'}
    elseif ($Lifecycle) {Note 'ALT-11 | 0.16.0 | local synthetic session'}
    elseif ($Suite) {Note 'ALT-10 suite 1 | 0.16.0 | synthetic refusal only'}
    else {Note 'ALT-10 control 3 | 0.16.0 | no login'}
    Write-Host ("Report: "+[IO.Path]::GetFileName($report))
    $phase='preflight paths and session'
    $session=(Get-Process -Id $PID).SessionId
    $install=Join-Path ${env:ProgramFiles(x86)} $ideName
    $ide=Join-Path $install 'plsqldev.exe'
    $personal=Join-Path $env:APPDATA "$ideName/Preferences"
    $virtual=Join-Path $env:LOCALAPPDATA "VirtualStore/Program Files (x86)/$ideName/Preferences"
    $builds=Split-Path $PSScriptRoot -Parent
    $source=Join-Path $PSScriptRoot $dllName
    $work=Join-Path $env:TEMP $tag
    $bin=Join-Path $work 'bin'
    $prefs=Join-Path $work 'Preferences'
    $defaults=Join-Path $work 'Defaults'
    $logDir=Join-Path $work 'events'
    $target=Join-Path $bin $dllName
    Check-Host
    Require-Closed
    $phase='parameter overrides'
    Check-Params
    $phase='source checksum'
    if ((Digest $source) -ne $hash) {throw 'source'}
    if ($Suite -or $Lifecycle) {
        Invoke-Suite
        $success=$true
        return
    }
    $phase='previous 0.6.0 profile lookup'
    Prepare-Profile
    Note 'READY private profile | three overrides | verified SHA256'
    $phase='ordinary profile preflight'
    $null=Snapshot
    $phase='baseline shortcut, role and Oracle module'
    $oracle=Shortcut 'BEFORE'
    $phase='locking and snapshot'
    $before=$null
    $test=$null
    try {
        $before=@(Snapshot -Lock)
        Check-Params
        $locks.Add([IO.File]::Open($target,'Open','Read','Read'))
        if ((Digest $target) -ne $hash) {throw 'integrity'}
        Note "GUARD locked settings=$($locks.Count-1)"
        $phase='isolated startup'
        Write-Host 'Test IDE opens automatically. Do NOT enter credentials. Wait for the close prompt.'
        $test=Start-Probe
        try {
            $phase='test DLL detection'
            Observe-Probe $test
        } finally {
            Write-Host 'Cancel the TEST dialog and exit the test IDE. Waiting for exit...'
            $test.WaitForExit()
        }
        $phase='test exit'
        if (!$test.HasExited -or $test.ExitCode -ne 0) {throw 'abnormal exit'}
    } finally {
        foreach ($lock in $locks) {$lock.Dispose()}
        if ($test -and $test.HasExited -and $before) {
            $lastPhase=$phase
            $phase='checking ordinary settings after test'
            Check-Snapshot
            Note 'UNCHANGED monitored settings and OCI registry values'
            $phase=$lastPhase
        }
    }
    $phase='final shortcut, role and Oracle module'
    if ((Shortcut 'AFTER') -cne $oracle) {throw 'client changed'}
    Note 'PASS same Oracle path and SHA256 | normal exit only'
    $success=$true
} catch {
    # Log only enumerated reasons and numeric diagnostics. Never print raw exceptions.
    $fault=$_
    $hints=@{
        'not owned'='The test process could not be verified. No forced termination.'
        'no refusal'='Expected attach failure and returned error text were not confirmed.'
        'window still open'='Close the remaining IDE manually. Do not log in.'
        'unexpected exit'='Unexpected process exit during the control.'
        'wrong IDE'='Cannot confirm a single expected IDE process.'
        'client changed'='Oracle DLL path or SHA256 differs from baseline.'
        'unexpected attach'='Unexpected successful attachment or session attempt.'
        'not interrupted'='Forced interruption not confirmed.'
        'WRONG_SHELL'='Use SysWOW64 Windows PowerShell 5.1 (32-bit).'
        'ELEVATED'='Start a regular PowerShell window without Run as administrator.'
        'TEMP_INVALID'='TEMP must be an existing directory on a local drive.'
        'TEMP_LINK'='TEMP is a reparse point. Stop and check the test environment.'
        'IDE_NOT_FOUND'='PL/SQL Developer 15 x86 was not found at the expected location.'
        'IDE_VERSION'='Expected PL/SQL Developer 15.0.3.2059 x86.'
        'IDE_RUNNING'='PL/SQL Developer is still running in this session. Save and close it first.'
        'override'='Check params.ini for startup overrides.'
        'link'='A settings location is a link or reparse point.'
        'source'='Expected the packaged 0.16.0 DLL beside this launcher.'
        'server startup'='The private local server did not return a valid READY port.'
        'server exit'='The private local server stopped unexpectedly.'
        'sql check'='The SQL x86 client did not complete its check.'
        'sql trace'='The SQL x86 trace was missing or invalid.'
        'window blocked'='The operator could not confirm an idle SQL Window.'
        'integrity'='Private executable or DLL checksum mismatch.'
        'self test'='The standalone session check failed before launching the test IDE.'
        'begin missing'='The IDE did not complete a local session begin.'
        'no unique template'='The previous temporary 0.6.0 profile was not found or is ambiguous.'
        'role missing'='Role selector was not confirmed.'
        'profile changed'='Monitored settings changed. Stop without editing preferences.'
        'not baseline Oracle'='Could not confirm the original Oracle 11g client.'
        'unexpected modules'='Could not confirm exactly one OCI module.'
        'load not confirmed'='Test DLL load could not be confirmed.'
    }
    $reason=$fault.Exception.Message
    $code='UNEXPECTED'
    $hint='See the check and line number in the report. Do not change preferences.'
    if ($hints.ContainsKey($reason)) {
        $code=$reason.ToUpperInvariant().Replace(' ','_')
        $hint=$hints[$reason]
    }
    $line=[int]$fault.InvocationInfo.ScriptLineNumber
    $hr=[int]$fault.Exception.HResult
    Note "STOP at $phase | code=$code line=$line hr=$hr | no automatic restore"
    Note $hint
    if ($Suite -or $Lifecycle) {Write-Host 'Close any remaining IDE manually without logging in. Do not change preferences.'}
} finally {
    if ($script:blockView) {Close-BlockView $script:blockView}
    if ($Lifecycle) {Note 'End of session check'} elseif ($Suite) {Note 'End of suite'} else {Note 'End of control'}
}
if (!$success) {exit 1}
