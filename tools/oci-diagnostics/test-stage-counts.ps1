# Synthetic inputs only. Keep the sequence checks independent of the stage counters.
Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
. "$PSScriptRoot/test-baseline.ps1"
. "$PSScriptRoot/baseline-stages.ps1"

$expected=@(Get-BaselineRequests "$PSScriptRoot/oracle11g.txt")
if ($expected.Count -ne 178) { throw 'Unexpected baseline length' }
$sourceRows=@(for ($i=0; $i -lt $expected.Count; $i++) { "$($i+1) $($expected[$i])" })
$reportRows=@($expected | ForEach-Object { "LOOKUP ALTORA $_" }) + @(
    'Images: 1 | unresolved: 0 | exit: 0x00000000'
    'TRACE requests=178 nulls=1 incomplete=0'
)
$counts='STAGES target=178 busy=0 invalid=0 symbol=0 registered=178 pending=0 completed=178 emitted=178 auxiliary=0'
$observerRows=$reportRows+$counts
Assert-BaselineStages $sourceRows $observerRows $reportRows 6>$null

function Assert-Rejected([string]$Case, [string[]]$Source=$sourceRows,
                         [string[]]$Observed=$observerRows, [string[]]$Reported=$reportRows) {
    try { Assert-BaselineStages $Source $Observed $Reported 6>$null }
    catch {
        # Do not mistake a binding or execution error for a diagnostic rejection.
        if ($_.Exception.GetType() -ne [System.Management.Automation.RuntimeException]) { throw }
        return
    }
    throw "Accepted damaged baseline $Case"
}

Assert-Rejected 'missing' -Observed $reportRows
Assert-Rejected 'duplicate' -Observed ($observerRows+$counts)
Assert-Rejected 'malformed second summary' -Observed ($observerRows+'STAGES target=178')
Assert-Rejected 'extra field' -Observed ($reportRows+($counts+' extra=0'))
Assert-Rejected 'missing field' -Observed ($reportRows+$counts.Replace(' auxiliary=0',''))
Assert-Rejected 'negative' -Observed ($reportRows+$counts.Replace('target=178','target=-178'))
Assert-Rejected 'non-numeric' -Observed ($reportRows+$counts.Replace('busy=0','busy=x'))
Assert-Rejected 'observer empty' -Observed @()
Assert-Rejected 'report empty' -Reported @()
Assert-Rejected 'report truncated' -Reported $reportRows[0..178]
Assert-Rejected 'summary only in report' -Observed $reportRows -Reported $observerRows

foreach ($pair in ($counts.Split(' ') | Select-Object -Skip 1)) {
    $key,$value=$pair.Split('=')
    $wrong=if ($value -eq '0') { 1 } else { 177 }
    Assert-Rejected $key -Observed ($reportRows+$counts.Replace($pair,"$key=$wrong"))
}
$pending=$counts.Replace('pending=0','pending=1').Replace('completed=178','completed=177').Replace('emitted=178','emitted=177')
Assert-Rejected 'missing return' -Observed ($reportRows+$pending)
$aux=$counts.Replace('target=178','target=179').Replace('registered=178','registered=179').Replace('completed=178','completed=179').Replace('auxiliary=0','auxiliary=1')
Assert-Rejected 'auxiliary lookup' -Observed ($reportRows+'AUX_LOOKUP ALTORA FOUND OCIEnvCreate'+$aux)

foreach ($position in 67,159) {
    # Drop one event without changing the counters or renumbering the fixture.
    $indices=0..($position-2)+$position..177
    Assert-Rejected "fixture $position" -Source $sourceRows[$indices]
    Assert-Rejected "observer $position" -Observed $observerRows[($indices+178..180)]
    Assert-Rejected "report $position" -Reported $reportRows[($indices+178..179)]
}
Write-Host 'PASS synthetic stage counts and lookup sequences'

# A missing entry in both downstream logs must still fail on the first run.
function Assert-Boundary([string]$Name,[string[]]$Events,[string[]]$Delivered,[string]$Summary) {
    $result=@()
    $failed=$false
    try {
        Assert-BaselineStages $sourceRows ($Events+$Summary) $Delivered 6>&1 |
            ForEach-Object { $result+=$_.ToString() }
    } catch {
        if (!$_.Exception.Message.StartsWith('INCOMPLETE baseline')) { throw }
        $failed=$true
    }
    if (!$failed -or $result.Count -ne 2 -or $result[1] -cne "First count mismatch: $Name") {
        throw "Missing counter boundary $Name"
    }
}
foreach ($position in 117,131,167) {
    $indices=0..($position-2)+$position..177
    $short=$reportRows[($indices+178..179)]
    $short[177]='TRACE requests=177 nulls=1 incomplete=0'
    $entry=$counts.Replace('=178','=177')
    Assert-Boundary 'target' $short $short $entry
    Assert-Boundary 'registration' $short $short ($entry.Replace('target=177','target=178'))
    Assert-Boundary 'completion' $short $short $pending
    Assert-Boundary 'output' $short $short ($counts.Replace('emitted=178','emitted=177'))
    Assert-Boundary 'observer' $short $short $counts
    Assert-Boundary 'report' $reportRows $short $counts
    Assert-Boundary 'unavailable' $short $short 'STAGES invalid'
}
Write-Host 'PASS synthetic loss boundaries for positions 117, 131 and 167'
