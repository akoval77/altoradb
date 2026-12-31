# Only the dedicated Linux/Wine synthetic fixture produces this record.
function Assert-BaselineStages([string[]]$Fixture,[string[]]$Observer,[string[]]$Report) {
    $lines=@($Observer -imatch '^\s*STAGES')
    $names='target','busy','invalid','symbol','registered','pending','completed','emitted','auxiliary'
    $pattern='^STAGES '+(($names | ForEach-Object { $_+'=[0-9]{1,10}' }) -join ' ')+'\z'
    $valid=$lines.Count -eq 1 -and $lines[0] -cmatch $pattern
    $summary=if ($valid) { $lines[0] } else { 'STAGES unavailable' }
    $observed=@($Observer -cmatch '^LOOKUP ').Count
    $reported=@($Report -cmatch '^LOOKUP ').Count
    # Print only validated counters, even when an input file is incomplete.
    Write-Host "Synthetic baseline fixture=$($Fixture.Count) observer=$observed report=$reported | $summary"

    # A count mismatch locates the first differing total, not its cause.
    # Do not print unvalidated input, even on a broken or missing summary.
    $where=if ($Fixture.Count -ne 178) { 'fixture' }
    elseif (!$valid) { 'unavailable' }
    else {
        $stage=@{}
        foreach ($pair in ($summary.Split(' ') | Select-Object -Skip 1)) {
            $key,$value=$pair.Split('=')
            $stage[$key]=[long]$value
        }
        if ($stage.target -ne 178) { 'target' }
        elseif ($stage.registered -ne 178 -or $stage.busy -or $stage.invalid -or $stage.symbol) { 'registration' }
        elseif ($stage.completed -ne 178 -or $stage.pending) { 'completion' }
        elseif ($stage.emitted -ne 178 -or $stage.auxiliary) { 'output' }
        elseif ($observed -ne 178) { 'observer' }
        elseif ($reported -ne 178) { 'report' }
    }
    if ($where) { Write-Host "First count mismatch: $where" }

    $expected=@(Get-BaselineRequests "$PSScriptRoot/oracle11g.txt")
    Assert-BaselineTrace fixture $expected $Fixture
    Assert-BaselineTrace observer $expected $Observer
    Assert-BaselineTrace report $expected $Report
    if ($summary -cne 'STAGES target=178 busy=0 invalid=0 symbol=0 registered=178 pending=0 completed=178 emitted=178 auxiliary=0') {
        throw 'INCOMPLETE baseline stage counts'
    }
}

function Test-BaselineRun([string]$Root,[string]$Run) {
    if ($Run -cnotmatch '^AltoraP0[0-9a-f]{12}$') { throw 'Missing synthetic baseline run' }
    function Read-Lines([string]$Path) {
        if (Test-Path -LiteralPath $Path -PathType Leaf) { Get-Content -LiteralPath $Path }
    }
    $fixture=@(Read-Lines "$Root/$Run/fixture.log")
    $observer=@(Read-Lines "$Root/$Run/observer.log")
    $report=@(Read-Lines "$Root/reports/P0-Diagnostic-$Run.txt")
    Assert-BaselineStages $fixture $observer $report
}
