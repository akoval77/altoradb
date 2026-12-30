# Only the synthetic baseline makes this exact sequence of requests.
function Get-BaselineRequests([string]$Path) {
    $rows=@(Get-Content -LiteralPath $Path)
    if ($rows.Count -ne 173 -or ($rows -cnotmatch '^(FOUND|NULL) [A-Za-z0-9]+$') -or
        (($rows -clike 'NULL *') -join ',') -cne 'NULL OCIStmtGetNextResult') {
        throw 'Invalid synthetic baseline'
    }
    $rows + @('FOUND OCIEnvCreate','FOUND OCIHandleAlloc','FOUND OCIHandleFree',
              'FOUND OCIServerAttach','FOUND OCIErrorGet')
}

function Assert-BaselineTrace([string]$Stage,[string[]]$Expected,[string[]]$Lines) {
    $fixture=$Stage -eq 'fixture'
    $actual=$Lines
    # The report also contains a deliberately failed 'Lookup control attempt'.
    if (!$fixture) { $actual=@($Lines -cmatch '^\s*(?:AUX_)?LOOKUP\b') }
    for ($i=0; $i -lt [Math]::Max($Expected.Count,$actual.Count); $i++) {
        $prefix=if ($fixture) { "$($i+1) " } else { 'LOOKUP ALTORA ' }
        if ($i -ge $Expected.Count -or $i -ge $actual.Count -or $actual[$i] -cne ($prefix+$Expected[$i])) {
            throw "INCOMPLETE baseline $Stage index=$($i+1) expected=$($Expected.Count) actual=$($actual.Count)"
        }
    }
    if ($fixture) { return }
    $trace=@($Lines -imatch '^\s*TRACE')
    $images=@($Lines -imatch '^\s*Images:')
    if ($trace.Count -ne 1 -or $trace[0] -cne 'TRACE requests=178 nulls=1 incomplete=0' -or
        $images.Count -ne 1 -or $images[0] -cnotmatch '^Images: \d+ [|] unresolved: 0 [|] exit: 0x00000000$') {
        throw "INCOMPLETE baseline $Stage counters or exit"
    }
}

function Test-BaselineTrace([string[]]$Expected) {
    $rows=@($Expected | ForEach-Object { "LOOKUP ALTORA $_" })
    $summary='TRACE requests=178 nulls=1 incomplete=0'
    $short='TRACE requests=177 nulls=1 incomplete=0'
    $exitLine='Images: 1 | unresolved: 0 | exit: 0x00000000'
    Assert-BaselineTrace observer $Expected ($rows+$summary+$exitLine)

    function Reject([string]$where,[string[]]$inputRows,[string]$trace=$summary,[string]$end=$exitLine) {
        try { Assert-BaselineTrace observer $Expected ($inputRows+$trace+$end) }
        catch {
            if ($_.Exception.Message.StartsWith("INCOMPLETE baseline observer $where")) { return }
            throw
        }
        throw "Accepted damaged baseline $where"
    }
    $lost=$rows[0..107]+$rows[109..177]
    Reject 'index=109 expected=178 actual=177' $lost $short
    Reject 'index=109 ' $lost
    Reject 'index=178 ' $rows[0..176] $short
    Reject 'index=109 ' ($rows[0..107]+$rows[107]+$rows[109..177])
    Reject 'index=109 ' ($rows[0..107]+$rows[109,108]+$rows[110..177])
    $changed=$rows.Clone()
    $changed[108]='AUX_'+$rows[108]
    Reject 'index=109 expected=178 actual=178' $changed $short
    $changed[108]=$rows[108].Replace('OCITypeByName','OCITypeByname')
    Reject 'index=109 ' $changed
    $changed[108]=$rows[108].Replace('FOUND','NULL')
    Reject 'index=109 ' $changed
    Reject 'index=179 ' ($rows+$rows[177])
    Reject 'counters' $rows ''
    Reject 'counters' ($rows+$summary)
    Reject 'counters' $rows $short
    Reject 'counters' $rows 'TRACE requests=178 nulls=1 incomplete=1'
    Reject 'counters' $rows 'TRACE requests=178 nulls=0 incomplete=0'
    Reject 'counters' $rows $summary ($exitLine.Replace('0x00000000','0x00000001'))
    Reject 'counters' $rows $summary ($exitLine.Replace('unresolved: 0','unresolved: 1'))
}
