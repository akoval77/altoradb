# Linux test harness for the host script. Native programs run under Wine.
param([string]$Release,[switch]$BaselineOnly,[switch]$BaselineStages,[switch]$AfterSession)
$ErrorActionPreference = 'Stop'
if ($AfterSession -and (!$BaselineStages -or $BaselineOnly)) {
    throw 'AfterSession requires BaselineStages and cannot be combined with BaselineOnly'
}
. "$PSScriptRoot/test-baseline.ps1"
$baselineRequests=Get-BaselineRequests "$PSScriptRoot/oracle11g.txt"
Test-BaselineTrace $baselineRequests
Write-Host 'PASS synthetic lookup checks | omission, duplicate, order, AUX, case, result, counters, exit'
$tmp=Join-Path ([IO.Path]::GetTempPath()) ('p0 test '+[guid]::NewGuid())
$env:TEMP=$tmp
$env:ALTORA_OCI_PROBE_DIR='old'
${env:ProgramFiles(x86)}=$tmp
$scriptFolder=Join-Path $tmp 'altoradb-oci-p1-0.16.0-windows-x86'
$profileDir=Join-Path $tmp 'AltoraP0000000000001/Preferences/sample'
$ideDir=Join-Path $tmp 'PLSQL Developer 15'
$reports=Join-Path $tmp 'reports'
$old=Join-Path $tmp 'altoradb-oci-p0-0.1.0-windows-x86/altora_oci_probe.dll'
$env:WINEDEBUG='-all'
[void](New-Item -ItemType Directory -Path $profileDir -Force)
[void](New-Item -ItemType Directory -Path $ideDir)
Copy-Item -Recurse -LiteralPath $Release -Destination $scriptFolder
$ini=Join-Path $profileDir 'default.ini'
$exe=Join-Path $ideDir 'plsqldev.exe'
& i686-w64-mingw32-gcc -std=c11 -municode -O2 '-Wl,--no-insert-timestamp' -Wall -Wextra -Werror "$PSScriptRoot/fixture.c" -o $exe
if ($LASTEXITCODE) {throw 'compile failed'}
if ($BaselineStages) {
    . "$PSScriptRoot/baseline-stages.ps1"
    $stageWatcher=Join-Path $tmp 'stage-observer.exe'
    & i686-w64-mingw32-gcc -std=c11 -municode -Os -Wall -Wextra -Werror -DALTORA_BASELINE_STAGES "$PSScriptRoot/watcher.c" -o $stageWatcher
    if ($LASTEXITCODE) {throw 'stage observer compile failed'}
}
function Get-Item {param($LiteralPath)
 [pscustomobject]@{VersionInfo=@{FileVersion='15.0.3.2059'}}}
# All fixtures live under /tmp on Wine's Z: drive.
function Convert-TestPath([string]$p) { return 'Z:'+$p.Replace('/','\') }
function Invoke-WineClient([string]$app,[string]$image,[string]$case) {
    $saved=$env:ALTORA_OCI_PROBE_DIR
    $env:ALTORA_OCI_PROBE_DIR=(Convert-TestPath $saved)
    $env:WINEPATH=(Convert-TestPath (Split-Path $image -Parent))
    try { & wine $app (Convert-TestPath $image) $case } finally { $env:ALTORA_OCI_PROBE_DIR=$saved }
}
function Invoke-WineSelfTest([string]$app,[string]$child) {
    $saved=$env:ALTORA_OCI_PROBE_DIR
    $env:ALTORA_OCI_PROBE_DIR=(Convert-TestPath $saved)
    if ($env:TEST_CASE -eq 'baseline' -and $attempt -eq 1) {
        $env:ALTORA_OCI_PROBE_DIR=$saved
        return 'TRACE requests=8 nulls=4 incomplete=0'
    }
    try { & wine $app control (Convert-TestPath $child) } finally { $env:ALTORA_OCI_PROBE_DIR=$saved }
}
function Invoke-WineObserver([string]$app,[string]$tag,[string]$client) {
    $saved=$env:ALTORA_OCI_PROBE_DIR
    $env:ALTORA_OCI_PROBE_DIR=(Convert-TestPath $saved)
    $dir=Join-Path $tmp "$tag/bin"
    if ($kind -eq 'ORACLE') { $dir=$ideDir; $img='oci.dll' } else { $img='altora_oci_probe.dll' }
    $env:WINEPATH=(Convert-TestPath $dir)
    $env:TEST_IMAGE=(Convert-TestPath (Join-Path $dir $img))
    $cloned=Join-Path $tmp "$tag/Preferences/sample/default.ini"
    if ((Get-Content $cloned -Raw) -notlike "*$dir/$img*") {throw 'test profile not changed'}
    try {
        if ($env:TEST_CASE -eq 'baseline') {
            if ($BaselineStages) {
                $stageContext.Run=$tag
                $app=$stageWatcher
            }
            & wine $app $tag (Convert-TestPath $client) | Tee-Object -FilePath (Join-Path $tmp "$tag/observer.log")
            Move-Item -LiteralPath (Join-Path $ideDir 'fixture.log') -Destination (Join-Path $tmp "$tag/fixture.log")
        } else { & wine $app $tag (Convert-TestPath $client) }
    } finally { $env:ALTORA_OCI_PROBE_DIR=$saved }
}
$script=Join-Path $scriptFolder 'Diagnose.ps1'
$src=Get-Content $script -Raw
$ref=Join-Path $ideDir 'oci.dll'
& i686-w64-mingw32-gcc -shared -Os -o $ref "$PSScriptRoot/reference-fixture.c"
if ($LASTEXITCODE) {throw 'reference compile failed'}
$src=$src.Replace('& $check $target $case','Invoke-WineClient $check $target $case').Replace('& $watch $which $ide','Invoke-WineObserver $watch $which $ide').Replace('& $watch control $smoke','Invoke-WineSelfTest $watch $smoke').Replace('& $check $target replay',"Invoke-WineClient `$check `$target 'replay'")
Set-Content $script $src
Copy-Item -LiteralPath "$scriptFolder/oracle11g.txt" -Destination $ideDir
$guarded=$false
try { & $script -ProbeOnly } catch { $guarded=$_.Exception.Message.Contains('-IsolatedTest') }
if (!$guarded -or (Test-Path -LiteralPath $reports)) {throw 'Expected refusal before startup'}
$settings=@{IsolatedTest=$true;ProfileId='AltoraP0000000000001';TemplateLibrary=$old}
$cases='session','baseline','compare','call','unknown','empty','stop'
if ($AfterSession) { $cases=@('session','baseline') }
elseif ($BaselineOnly -or $BaselineStages) { $cases=@('baseline') }
foreach ($case in $cases) {
    $env:TEST_CASE=$case
    $enc=if ($case -eq 'call') {'Unicode'} else {'UTF8'}
    Set-Content $ini "SECRET_FIXTURE OCI=$old" -Encoding $enc
    $save=(Get-FileHash $ini).Hash
    $env:PATH0=$env:PATH
    $env:ALTORA_OCI_TEST_PORT='previous'
    $env:ALTORA_OCI_PROTOCOL='11'
    $env:ALTORA_OCI_EXTENSIONS='invalid'
    $env:ALTORA_OCI_LOCAL_ATTACH='previous'
    if ($BaselineStages -and $case -eq 'baseline') {
        $stageContext=@{Run=''}
        try { & $script @settings -ProbeOnly }
        catch {
            # Preserve the primary failure even if the report is incomplete.
            $primary=$_
            if ($stageContext.Run) {
                try { Test-BaselineRun $tmp $stageContext.Run }
                catch { Write-Host 'Incomplete synthetic baseline after failure' }
            }
            throw $primary
        }
        Test-BaselineRun $tmp $stageContext.Run
    } elseif ($case -eq 'compare') { & $script @settings -OracleLibrary $ref }
    else { & $script @settings -ProbeOnly -LocalAttach:($case -eq 'session') }
    if ($env:ALTORA_OCI_TEST_PORT -ne 'previous') {throw 'port leaked'}
    if ($env:ALTORA_OCI_PROTOCOL -ne '11' -or $env:ALTORA_OCI_EXTENSIONS -ne 'invalid') {throw 'protocol leaked'}
    if ($env:ALTORA_OCI_LOCAL_ATTACH -ne 'previous') {throw 'attach flag leaked'}
    if ($save -ne (Get-FileHash $ini).Hash -or $env:ALTORA_OCI_PROBE_DIR -ne 'old' -or $env:PATH0 -ne $env:PATH) {throw 'changed state'}
    $last=Get-ChildItem $reports -File | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    $text=Get-Content $last.FullName -Raw
    if($text -match 'PRIVATE_FIXTURE|SECRET_FIXTURE|sample|AltoraP0000000000001' -or $text -notlike '*PASS all*End of test*') {throw $text}
    if (!$text.Contains('PASS baseline | 173/173 Oracle 11g | 172 FOUND | NULL OCIStmtGetNextResult | calls=0')) {throw 'Missing baseline'}
    if (!$text.Contains("Manifest SHA256 $((Get-FileHash "$scriptFolder/SHA256SUMS").Hash.ToLowerInvariant())")) {throw 'Missing manifest digest'}
    if ($case -eq 'session') {
        if ($text -cnotmatch '(?m)^IDE local [|] attachOK=[2-9] serverBound=[2-9] sessionBegin=[2-9] ALT-00002 returned=[2-9]' -or
            $text -cmatch '(?m)^(?:PARTIAL|INCOMPLETE) ') {throw 'Local attach failed'}
    }
    if ($case -eq 'baseline') {
        $run=$last.BaseName.Substring('P0-Diagnostic-'.Length)
        foreach ($stage in 'fixture','observer') {
            Assert-BaselineTrace $stage $baselineRequests (Get-Content -LiteralPath (Join-Path $tmp "$run/$stage.log"))
        }
        $reportLines=Get-Content -LiteralPath $last.FullName
        Assert-BaselineTrace report $baselineRequests $reportLines
        $calls=@($reportLines -cmatch '^CALL ')
        $pidLines=@($reportLines -cmatch '^IDE PID: ')
        if ($pidLines.Count -ne 1 -or $pidLines[0] -cnotmatch '^IDE PID: (\d+)$') {throw 'INCOMPLETE baseline PID'}
        $dllLog=Get-Content -LiteralPath (Join-Path $tmp "$run/events/p0-$($Matches[1]).log")
        if ($calls.Count -ne 45 -or (($dllLog -cmatch '^CALL ') -join "`n") -cne ($calls -join "`n")) {
            throw 'INCOMPLETE baseline calls'
        }
        foreach ($line in @('Lookup control attempt 1 failed','IDE total | resolutions=172 calls=45','FIRST CALL | CALL OCIEnvCreate',
            'IDE offline | envOK=3 attachRefused=3 ALT-00001 returned=3','IDE vs recorded | seen=173/173 different=0 extra=0',
            'ABSENT_BOTH OCIStmtGetNextResult | A=0/1 O=0/1 replay=NULL code=127',
            'SUMMARY unique=173 missing=0 referenceOnly=0 absentBoth=1 resolutionErrors=0')) {
            if (!$text.Contains($line)) {throw "Missing $line"}
        }
        if ($text -cmatch '(?m)^(?:PARTIAL|INCOMPLETE) ') {throw 'incomplete baseline'}
        Write-Host "PASS synthetic baseline $run | fixture=178 observer=178 report=178 calls=45"
    }
    if ($case -eq 'stop' -and $text -notlike '*exit: 0x0000004A*FIRST CALL | CALL_STOP OCIPStreamFromXMLType*INCOMPLETE ALTORA*') {throw 'no stop marker'}
    if($case -eq 'compare') {
        foreach ($line in @('MISSING OCITestMissing | A=0/1 O=1/0 replay=NULL code=127',
            'MISSING OCITestAfterStop | A=0/0 O=1/0 replay=NULL code=127',
            'PRESENT OCIAttrGet | A=2/0 O=2/0','ABSENT_BOTH OCINotOnEither',
            'ORDINAL_REVIEW #65534','AUX_LOOKUP ORACLE NULL OCIOnlyFromDll',
            'SUMMARY unique=7 missing=3 referenceOnly=2 absentBoth=2 resolutionErrors=0')) {
            if (!$text.Contains($line)) { throw "Missing $line" }
        }
        if ($text -cmatch '(?m)^(?:PARTIAL|INCOMPLETE) ') {throw 'incomplete trace'}
    }
    if($case -eq 'call' -and $text -notlike '*LOAD altora*UNLOAD altora*ATTACH main*CALL OCIEnvCreate*rc=-1*DETACH main*resolutions=2 calls=1*') {throw $text}
    if($case -eq 'unknown' -and $text -notlike '*resolutions=1 calls=0*ABSENT_UNCONFIRMED OCIUnknownTest*') {throw $text}
    if($case -eq 'empty' -and $text -notlike '*resolutions=0 calls=0*INCOMPLETE ALTORA*') {throw $text}
}
