param([switch]$ProbeOnly, [switch]$LocalAttach, [switch]$IsolatedTest,
      [ValidatePattern('^AltoraP0[0-9a-fA-F]{12}$')][string]$ProfileId,
      [string]$TemplateLibrary, [string]$OracleLibrary)
$ErrorActionPreference = 'Stop'
# Confirmation only. This switch does not sandbox the IDE.
if (!$IsolatedTest) {throw 'Use a disposable Windows VM without real profiles and specify -IsolatedTest.'}
if (!$ProfileId -or !$TemplateLibrary) {throw 'Provide -ProfileId and -TemplateLibrary from a disposable test profile.'}
if ($ProbeOnly -and $OracleLibrary) {throw 'Do not specify -OracleLibrary together with -ProbeOnly.'}
if (!$ProbeOnly -and !$OracleLibrary) {throw 'Specify -ProbeOnly or an explicit -OracleLibrary for the reference pass.'}
if (![IO.Path]::IsPathRooted($TemplateLibrary)) {throw 'TemplateLibrary must be an absolute path.'}
if ($OracleLibrary -and (![IO.Path]::IsPathRooted($OracleLibrary) -or
    [IO.Path]::GetFileName($OracleLibrary) -ine 'oci.dll' -or !(Test-Path -LiteralPath $OracleLibrary -PathType Leaf))) {
    throw 'An explicit path to the reference oci.dll is required.'
}
$root = $PSScriptRoot
$parent = Split-Path -Parent $root
$reports = Join-Path $parent 'reports'
[void](New-Item -ItemType Directory -Force -Path $reports)
$tag = 'AltoraP0'+[guid]::NewGuid().ToString('N').Substring(0,12)
$report = Join-Path $reports ("P0-Diagnostic-$tag.txt")
[void](New-Item -ItemType File -Path $report)
function Note([string]$text) {
    Add-Content -LiteralPath $report -Encoding UTF8 -Value $text
    Write-Host $text
}
Write-Host "Report: $report"
$phase = 'preflight'
$oldDir = $env:ALTORA_OCI_PROBE_DIR
$oldPath = $env:PATH
$oldAttach = $env:ALTORA_OCI_LOCAL_ATTACH
$oldPort = $env:ALTORA_OCI_TEST_PORT
$oldProtocol = $env:ALTORA_OCI_PROTOCOL
$oldExtensions = $env:ALTORA_OCI_EXTENSIONS
$oldSession = $env:ALTORA_OCI_LOCAL_SESSION
try {
    Note 'Altora P1 | diagnostic 0.16.0 | GetProcAddress x86'
    if ($LocalAttach -and !$ProbeOnly) {throw 'LocalAttach requires ProbeOnly'}
    $env:ALTORA_OCI_LOCAL_ATTACH=$null
    $env:ALTORA_OCI_TEST_PORT=$null
    $env:ALTORA_OCI_PROTOCOL=$null
    $env:ALTORA_OCI_EXTENSIONS=$null
    $env:ALTORA_OCI_LOCAL_SESSION=$null
    $session = (Get-Process -Id $PID).SessionId
    if (Get-Process -Name plsqldev -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }) {
        throw 'Save your work and close PL/SQL Developer first.'
    }
    $ide = Join-Path ${env:ProgramFiles(x86)} 'PLSQL Developer 15\plsqldev.exe'
    if ((Get-Item -LiteralPath $ide).VersionInfo.FileVersion -notlike '15.0.3.2059*') { throw 'Unexpected IDE version' }
    $phase='bundle'
    $manifest=Join-Path $root 'SHA256SUMS'
    if ((Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash -ne '@MANIFEST@') {throw 'Unexpected manifest'}
    Note 'Manifest SHA256 @MANIFEST@'
    Note "Local attach enabled | $LocalAttach"
    $work=Join-Path $env:TEMP $tag
    $bin=Join-Path $work 'bin'
    $control=Join-Path $work 'control'
    $logs=Join-Path $work 'events'
    $prefs=Join-Path $work 'Preferences'
    [void](New-Item -ItemType Directory -Path $work)
    foreach($dir in $bin,$control,$logs,$prefs) { [void](New-Item -ItemType Directory -Path $dir) }
    foreach ($line in Get-Content -LiteralPath $manifest) {
        if ($line -notmatch '^([a-f0-9]{64})  ([a-z0-9_-]+[.](dll|exe|txt))$') {throw 'Bad manifest'}
        $file=$Matches[2]; $hash=$Matches[1]
        $dest=Join-Path $bin $file
        Copy-Item -LiteralPath (Join-Path $root $file) -Destination $dest
        if ((Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash -ne $hash) {throw "Hash mismatch $file"}
    }
    $names=@(Get-Content (Join-Path $bin 'functions.txt') | Where-Object {$_ -notmatch '^#'} | ForEach-Object {$_ -split '\s+'} | Where-Object {$_})
    Note "Verified bundle | candidates=$($names.Count)"
    $phase='profile'
    $source=Join-Path (Join-Path $env:TEMP $ProfileId) 'Preferences'
    $original=$TemplateLibrary
    $target=Join-Path $bin 'altora_oci_probe.dll'
    $oracle=$OracleLibrary
    $refTag='AltoraP0'+[guid]::NewGuid().ToString('N').Substring(0,12)
    $referencePrefs=Join-Path (Join-Path $env:TEMP $refTag) 'Preferences'
    $useOracle=(!$ProbeOnly -and (Test-Path -LiteralPath $oracle -PathType Leaf))
    if ($useOracle) { [void](New-Item -ItemType Directory -Path $referencePrefs -Force) }
    function Copy-ClientPreference($f,$destination,$replacementPath) {
    # Clone only personal settings containing the original probe path, never edit originals.
    $latin=[Text.Encoding]::GetEncoding(28591)
        $bytes=[IO.File]::ReadAllBytes($f.FullName)
        $text=$latin.GetString($bytes)
        $converted=$text
        foreach ($encoding in @([Text.Encoding]::UTF8,[Text.Encoding]::Unicode)) {
            $pattern=$latin.GetString($encoding.GetBytes($original))
            $pos=$converted.IndexOf($pattern,[StringComparison]::OrdinalIgnoreCase)
            if ($pos -lt 0) {continue}
            if ($encoding.CodePage -eq 65001 -and $replacementPath -match '[^\x00-\x7F]') {throw 'Non-ASCII temporary path with unknown settings encoding'}
            $replacement=$latin.GetString($encoding.GetBytes($replacementPath))
            if ($replacement.IndexOf($pattern,[StringComparison]::OrdinalIgnoreCase) -ge 0) {throw 'Ambiguous template path'}
            do {
                $converted=$converted.Remove($pos,$pattern.Length).Insert($pos,$replacement)
                $pos=$converted.IndexOf($pattern,[StringComparison]::OrdinalIgnoreCase)
            } while ($pos -ge 0)
        }
        if ($converted -ceq $text) {return $false}
        $out=Join-Path $destination ($f.FullName.Substring($source.Length+1))
        [void](New-Item -ItemType Directory -Path (Split-Path $out -Parent) -Force)
        [IO.File]::WriteAllBytes($out,$latin.GetBytes($converted))
        return $true
    }
    $changed=0
    foreach ($f in Get-ChildItem -LiteralPath $source -File -Recurse) {
        if ($f.Length -gt 4MB -or $f.Extension -notin '.ini','.prefs','.xml','.txt','.cfg') {continue}
        if (Copy-ClientPreference $f $prefs $target) {
            ++$changed
            if ($useOracle -and !(Copy-ClientPreference $f $referencePrefs $oracle)) {throw 'Reference profile not ready'}
        }
    }
    if (!$changed) {throw 'Test setting not located. Original profile unchanged.'}
    Note "Private test profile prepared | settings files=$changed"
    $phase='control'
    $env:ALTORA_OCI_PROBE_DIR=$control
    $env:PATH=$bin+';'+$oldPath
    $check=Join-Path $control 'diag-check.exe'
    Copy-Item -LiteralPath (Join-Path $bin 'diag-check.exe') -Destination $check
    Copy-Item -LiteralPath (Join-Path $bin 'functions.txt') -Destination $control
    Push-Location -LiteralPath $control
    try {
        foreach ($case in 'load','all','call','login','regression','session') {
            $env:ALTORA_OCI_LOCAL_ATTACH=if ($case -eq 'session') {'1'} else {$null}
            $msg=& $check $target $case
            if ($LASTEXITCODE -ne 0 -or $msg -notmatch '^PASS child PID (\d+) [|] resolved (\d+)$') { throw "Control $case failed: $msg" }
            $hits=[int]$Matches[2]
            $log=Join-Path $control ("p0-"+$Matches[1]+'.log')
            $rows=@(Get-Content -LiteralPath $log)
            $calls=@($rows -clike 'CALL*')
            if ($rows[0] -ne 'ATTACH main' -or $rows -notcontains 'DETACH main') {throw 'Control attach/detach failed'}
            if ($case -eq 'load' -and ($hits -or $calls.Count)) {throw 'False lookup'}
            if ($case -eq 'all' -and ($hits -ne $names.Count -or $calls.Count)) {throw 'Resolution check failed'}
            if ($case -eq 'call' -and ($hits -ne 2 -or ($calls -join ';') -cne 'CALL OCIHandleAlloc type=0 extra=0 rc=-2')) {throw 'Call check failed'}
            if ($case -eq 'login') {
                if ($hits -ne 5 -or $calls.Count -ne 45 -or @($calls -clike 'CALL OCIErrorGet type=2 record=1 * rc=0').Count -ne 3) {throw 'Login check failed'}
                Note 'PASS offline | 3x9 calls + 18 frees | ALT-00001 text and code verified'
            }
            if ($case -eq 'regression' -and $calls.Count -ne 15) {throw '0.5.0 regression failed'}
            if ($case -eq 'session') {
                if (@($calls -clike 'CALL OCIServerAttach * rc=0').Count -lt 2 -or
                    @($calls -clike 'CALL OCISessionBegin * rc=-1').Count -lt 2 -or
                    @($calls -clike 'CALL OCIErrorGet * code=2 rc=0').Count -lt 2) {throw 'Session control failed'}
            }
            Note "PASS $case | resolved=$hits calls=$($calls.Count)"
        }
    } finally { $env:ALTORA_OCI_LOCAL_ATTACH=$null; Pop-Location }
    # Validate the full recorded sequence, independently of how far the IDE gets.
    $phase='baseline'
    $baseline=@(Get-Content -LiteralPath (Join-Path $bin 'oracle11g.txt'))
    $keys=[System.Collections.Generic.List[string]]::new()
    $expectedByName=[System.Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
    foreach ($entry in $baseline) {
        if ($entry -cnotmatch '^(FOUND|NULL) ([A-Za-z0-9]+)$') {throw 'Invalid baseline'}
        $keys.Add($Matches[2])
        $expectedByName.Add($Matches[2],$Matches[1])
    }
    if ($keys.Count -ne 173 -or (($baseline -clike 'NULL *') -join ',') -cne 'NULL OCIStmtGetNextResult') {throw 'Wrong baseline'}
    [IO.File]::WriteAllLines((Join-Path $control 'requests.txt'),$keys.ToArray(),[Text.Encoding]::ASCII)
    Push-Location -LiteralPath $control
    try {
        $rows=@(& $check $target replay)
        if ($LASTEXITCODE -ne 0 -or $rows.Count -ne 174 -or $rows[-1] -notmatch '^PASS child PID (\d+) [|] resolved 173$') {throw 'Baseline replay failed'}
        $events=@(Get-Content -LiteralPath (Join-Path $control ("p0-"+$Matches[1]+'.log')))
        if (($events -like 'CALL*') -or $events[0] -ne 'ATTACH main' -or $events -notcontains 'DETACH main') {throw 'Unexpected baseline events'}
        for ($i=0;$i -lt $keys.Count;$i++) {
            $code=if ($baseline[$i].StartsWith('FOUND ')) {'0'} else {'127'}
            if ($rows[$i] -cne "REPLAY $($baseline[$i]) $code") {
                Note "BASELINE MISMATCH index=$($i+1) expected=$($baseline[$i])"
                throw 'Unexpected baseline lookup'
            }
        }
    } finally { Pop-Location }
    Note 'PASS baseline | 173/173 Oracle 11g | 172 FOUND | NULL OCIStmtGetNextResult | calls=0'
    $phase='lookup'
    $watch=Join-Path $bin 'observe.exe'
    $smoke=Join-Path $bin 'lookup-check.exe'
    $expected=@('FOUND OCIAttrGet','FOUND OCIAttrGet','NULL OCIUnlistedTest','NULL #65534',
                'FOUND OCIAttrGet','NULL OCIUnlistedTest','FOUND OCIEnvCreate','FOUND olog','NULL OCIStmtGetNextResult')
    # Retry only our synthetic client. Never repeat an IDE session automatically.
    for ($attempt=1;$attempt -le 2;$attempt++) {
        $trace=& $watch control $smoke
        $actual=@($trace -cmatch '^LOOKUP ' | ForEach-Object { $_ -creplace '^LOOKUP ALTORA ','' })
        if ($LASTEXITCODE -eq 0 -and ($actual -join ';') -ceq ($expected -join ';') -and
            $trace -ccontains 'TRACE requests=9 nulls=4 incomplete=0') {break}
        Note "Lookup control attempt $attempt failed"
        foreach ($line in $trace) {
            if ($line -match '^(LOOKUP ALTORA (FOUND|NULL) [A-Za-z0-9_#]+|TRACE requests=\d+ nulls=\d+ incomplete=\d+|Images: \d+ [|] unresolved: \d+ [|] exit: 0x[0-9A-F]+)$') {Note "CONTROL $line"}
        }
        if ($attempt -eq 2) {
            Note 'INCOMPLETE lookup self-test'
            throw 'Cannot verify lookup tracing. No IDE started.'
        }
    }
    Note 'PASS lookup | 9 requests, 4 NULL, repeat, ordinal, second thread and reload'
    $symbol='(?:[A-Za-z0-9_$@?]{1,128}|#[0-9]{1,5})'
    $results=[System.Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
    $order=[System.Collections.Generic.List[string]]::new()
    $complete=$true
    $passes=@('ALTORA')
    if ($useOracle) { $passes+='ORACLE' } else { Note 'REFERENCE recorded Oracle 11g | no live Oracle pass' }
    if ($ProbeOnly) {
        Write-Host 'Test only: altora / test / 127.0.0.1:1/ALTORA_P0. Press OK once, note the error and exit. Never use real or saved credentials.'
    } else {
        Write-Host 'Control only: cancel each dialog and close the IDE. No credentials.'
    }
    foreach ($kind in $passes) {
        $phase=$kind
        $which=if ($kind -eq 'ALTORA') {$tag} else {$refTag}
        $env:PATH=if ($kind -eq 'ALTORA') {$bin+';'+$oldPath} else {$oldPath}
        $env:ALTORA_OCI_PROBE_DIR=$logs
        $env:ALTORA_OCI_LOCAL_ATTACH=if ($LocalAttach -and $kind -eq 'ALTORA') {'1'} else {$null}
        Note "IDE test $kind"
        $count=0; $bad=0; $status=$false; $cleanExit=$false; $procId=0
        $passOk=$true
        Push-Location -LiteralPath (Split-Path -Parent $ide)
        try {
            & $watch $which $ide | ForEach-Object {
                $s=[string]$_
                if ($s -cmatch "^LOOKUP (ALTORA|ORACLE) (FOUND|NULL) ($symbol)$") {
                    $owner=$Matches[1]; $result=$Matches[2]; $key=$Matches[3]
                    Note $s
                    if ($owner -cne $kind) { $passOk=$false }
                    else {
                        if (!$results.ContainsKey($key)) {
                            $order.Add($key)
                            $results[$key]=@{ALTORA_FOUND=0;ALTORA_NULL=0;ORACLE_FOUND=0;ORACLE_NULL=0}
                        }
                        $results[$key][$owner+'_'+$result]++
                        $count++
                        if ($result -eq 'NULL') {$bad++}
                    }
                } elseif ($s -cmatch "^AUX_LOOKUP (ALTORA|ORACLE) (FOUND|NULL) ($symbol)$") {
                    Note $s
                } elseif ($s -match '^TRACE requests=(\d+) nulls=(\d+) incomplete=(\d+)$') {
                    $status=([int]$Matches[1] -eq $count -and [int]$Matches[2] -eq $bad -and [int]$Matches[3] -eq 0)
                    Note $s
                } elseif ($s -match '^IDE PID: (\d+)$') {
                    $procId=[int]$Matches[1]; Note $s
                } elseif ($s -match '^Images: \d+ [|] unresolved: (\d+) [|] exit: (0x[0-9A-F]{8})$') {
                    $cleanExit=($Matches[1] -eq '0' -and $Matches[2] -eq '0x00000000'); Note $s
                } elseif ($s -match '^(?:UN)?LOAD (?:altora_oci_probe|oci)\.dll t=\d+ ms(?: span=\d+ ms)?$|^Process duration: \d+ ms$|^Altora loads=\d+ unloads=\d+ [|] Oracle loads=\d+ unloads=\d+$') {
                    Note $s
                }
            }
            if ($LASTEXITCODE -ne 0) {$passOk=$false}
        } finally { Pop-Location }
        if ($kind -eq 'ALTORA') {
            $file=Join-Path $logs "p0-$procId.log"
            $r=@($order | Where-Object { $results[$_].ALTORA_FOUND -gt 0 }).Count
            $linked=0; $ok=0; $begin=0; $denied=0
            $c=0; $first='NONE'; $returned=0; $attached=0; $initialized=0
            if (Test-Path -LiteralPath $file -PathType Leaf) {
                foreach ($row in Get-Content -LiteralPath $file) {
                    if ($row -in 'ATTACH main','DETACH main') {Note $row; continue}
                    if ($row -cmatch '^(CALL(?:_VERSION|_ERROR|_STOP|_NULL|_ZERO|_VOID|_NULL_REF)?) ([A-Za-z0-9]+)(?: (?:mode|type|extra|record|bytes|custom|wide|attr|code|rc)=-?[0-9]+)*$' -and $names -ccontains $Matches[2]) {
                        if (!$c) {$first=$row}
                        $c++
                        if ($row -clike 'CALL OCIEnv* rc=0') {$initialized++}
                        if ($row -clike 'CALL OCIServerAttach * rc=-1') {$attached++}
                        if ($row -clike 'CALL OCIServerAttach * rc=0') {$ok++}
                        if ($row -clike 'CALL OCIAttrSet type=3 attr=6 rc=0') {$linked++}
                        if ($row -clike 'CALL OCISessionBegin *') {$begin++}
                        if ($row -clike 'CALL OCIErrorGet type=2 record=1 * rc=0') {
                            if ($row -clike '* code=2 rc=0') {$denied++} else {$returned++}
                        }
                        Note $row
                    } else { $passOk=$false; Note 'Unrecognized event suppressed' }
                }
            } else { $passOk=$false; Note 'No main attach log' }
            Note "IDE total | resolutions=$r calls=$c"
            Note "FIRST CALL | $first"
            Note "IDE offline | envOK=$initialized attachRefused=$attached ALT-00001 returned=$returned"
            Note "IDE local | attachOK=$ok serverBound=$linked sessionBegin=$begin ALT-00002 returned=$denied"
            $seen=0; $different=0
            foreach ($key in $keys) {
                if (!$results.ContainsKey($key)) {continue}
                $seen++
                $expectedResult=$expectedByName[$key]
                $stats=$results[$key]
                if (($expectedResult -eq 'FOUND' -and $stats.ALTORA_NULL) -or
                    ($expectedResult -eq 'NULL' -and $stats.ALTORA_FOUND)) {
                    $different++
                    Note "IDE MISMATCH $key expected=$expectedResult"
                }
            }
            Note "IDE vs recorded | seen=$seen/173 different=$different extra=$($order.Count-$seen)"
        }
        if (!$count -or !$passOk -or !$status -or !$cleanExit) {
            $complete=$false
            Note "INCOMPLETE $kind | do not infer absence from missing events"
        }
    }
    $phase='replay'
    $env:PATH=$bin+';'+$oldPath
    $env:ALTORA_OCI_PROBE_DIR=$control
    $missing=0; $both=0; $indirect=0; $errors=0
    if ($order.Count) {
        [IO.File]::WriteAllLines((Join-Path $control 'requests.txt'),$order.ToArray(),[Text.Encoding]::ASCII)
        Push-Location -LiteralPath $control
        try {
            $rows=@(& $check $target replay)
            if ($LASTEXITCODE -ne 0 -or $rows.Count -ne $order.Count+1) {throw 'Invalid replay'}
        } finally { Pop-Location }
        if ($useOracle) {Note 'Comparison | A=Altora, O=Oracle live, values=found/null'}
        else {Note 'Comparison | A=Altora, O=Oracle recorded, values=found/null'}
        for ($i=0;$i -lt $order.Count;$i++) {
            $key=$order[$i]; $stats=$results[$key]
            if (!$useOracle -and $expectedByName.ContainsKey($key)) {
                $stats['ORACLE_'+$expectedByName[$key]]=1
            }
            if ($rows[$i] -cnotmatch "^REPLAY (FOUND|NULL) ($symbol) (\d+)$" -or $Matches[2] -cne $key) {throw 'Invalid lookup result'}
            $replay=$Matches[1]; $code=$Matches[3]
            if ($key.StartsWith('#')) { $state='ORDINAL_REVIEW' }
            elseif ($replay -eq 'FOUND') {
                $state=if ($stats.ALTORA_NULL) {'RUNTIME_FAILURE'} else {'PRESENT'}
            } elseif ($names -ccontains $key -or $stats.ALTORA_FOUND) { $state='RESOLUTION_FAILURE' }
            elseif ($stats.ORACLE_FOUND) {
                $state='MISSING'; $missing++
                if (!$stats.ALTORA_NULL) {$indirect++}
            } elseif ($stats.ORACLE_NULL) { $state='ABSENT_BOTH'; $both++ }
            else { $state='ABSENT_UNCONFIRMED' }
            if ($state -in 'RUNTIME_FAILURE','RESOLUTION_FAILURE') {$errors++}
            Note "$state $key | A=$($stats.ALTORA_FOUND)/$($stats.ALTORA_NULL) O=$($stats.ORACLE_FOUND)/$($stats.ORACLE_NULL) replay=$replay code=$code"
        }
    }
    Note "SUMMARY unique=$($order.Count) missing=$missing referenceOnly=$indirect absentBoth=$both resolutionErrors=$errors"
    if (!$complete) {Note 'PARTIAL | check pass status and reference availability'}
    Note 'End of test'
} catch {
    Note "STOP phase=$phase"
    throw
} finally {
    $env:PATH=$oldPath
    $env:ALTORA_OCI_TEST_PORT=$oldPort
    $env:ALTORA_OCI_PROTOCOL=$oldProtocol
    $env:ALTORA_OCI_EXTENSIONS=$oldExtensions
    $env:ALTORA_OCI_LOCAL_SESSION=$oldSession
    $env:ALTORA_OCI_LOCAL_ATTACH=$oldAttach
    $env:ALTORA_OCI_PROBE_DIR=$oldDir
}
