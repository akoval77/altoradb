# Linux pwsh. Exercise the complete host flow with simulated Windows process / registry APIs.
param([string]$Bundle=(Join-Path $PSScriptRoot '../../dist/altoradb-oci-p1-0.16.0-windows-x86'),
      [string]$Control=(Join-Path $Bundle 'Test-AltoraIsolation.ps1'),
      [string]$ReportFile)
$ErrorActionPreference='Stop'
if ($env:OS -eq 'Windows_NT') {throw 'Use a Linux test environment'}
$base=Join-Path ([IO.Path]::GetTempPath()) ('altora тест '+[guid]::NewGuid())
$docs=Join-Path $base 'builds/windows/altoradb-oci-p1-0.16.0-windows-x86'
$builds=Join-Path $base 'builds/windows'
$runId='AltoraP0123456789abc'
$reportText="Altora P0 | diagnostic 0.6.0 | GetProcAddress x86`nIDE local | attachOK=1 serverBound=1 sessionBegin=1 ALT-00002 returned=1`nEnd of test"
if ($ReportFile) {
    $reportText=Get-Content -LiteralPath $ReportFile -Raw
    $runId=([IO.Path]::GetFileNameWithoutExtension($ReportFile)).Substring('P0-Diagnostic-'.Length)
    if ($runId -notmatch '^AltoraP0[0-9a-f]{12}$') {throw 'report name'}
}
$old=@($env:ALTORA_OCI_EXTENSIONS,$env:ALTORA_OCI_BLOCK_MAP,$env:ALTORA_OCI_TEST_PORT,$env:APPDATA,$env:LOCALAPPDATA,$env:TEMP,${env:ProgramFiles(x86)})
function Put($path,$value,$enc='UTF8') {
    [void](New-Item -ItemType Directory -Force -Path (Split-Path $path))
    Set-Content -LiteralPath $path -Value $value -Encoding $enc
}
try {
    $env:ALTORA_OCI_EXTENSIONS='1536'
    $env:ALTORA_OCI_TEST_PORT='54321'
    $env:ALTORA_OCI_BLOCK_MAP='SECRET_inherited'
    $env:APPDATA=Join-Path $base 'profile'
    $env:LOCALAPPDATA=Join-Path $base 'local'
    ${env:ProgramFiles(x86)}=Join-Path $base 'program'
    $env:TEMP=Join-Path $base 'temp'
    $program=Join-Path ${env:ProgramFiles(x86)} 'PLSQL Developer 15'
    $ordinary=Join-Path $env:APPDATA 'PLSQL Developer 15/Preferences/NAME_PRIVATE/default.ini'
    $clientFile=Join-Path $base 'client/oci.dll'
    $ini=Join-Path $env:TEMP "$runId/Preferences/NAME_PRIVATE/default.ini"
    $prevDll=Join-Path $env:TEMP "$runId/bin/altora_oci_probe.dll"
    $oldLog=Join-Path $builds "reports/P0-Diagnostic-$runId.txt"
    Put $clientFile 'Oracle'
    Put $oldLog $reportText UTF8BOM
    Put (Join-Path $program 'Preferences/Default/default.ini') 'standard'
    Put (Join-Path $program 'params.ini') '# prefpath=ignored'
    [void](New-Item -ItemType Directory -Path $docs)
    $bundleCopy=$docs
    Copy-Item (Join-Path $Bundle 'altora_oci_probe.dll') $bundleCopy
    Copy-Item (Join-Path $Bundle 'diag-check.exe') $bundleCopy
    $testFile=Join-Path $docs 'control.ps1'
    $stub=@'
function Host-Info {
    if ($mode -eq 'unexpected') {throw 'SECRET NAME_PRIVATE C:\test'}
    [pscustomobject]@{Windows=$true;Bits=$(if ($mode -eq 'x64') {64} else {32});Major=5;Minor=1}
}
function Is-Elevated {return ($mode -eq 'admin')}
function Valid-TempPath {return ($mode -ne 'bad-temp')}
function Get-IdeVersion {
    if ($mode -eq 'no-exe') {return $null}
    if ($mode -eq 'old') {return '14.0'}
    '15.0.3.2059'
}
function Registry-State {if ($mode -eq 'reg' -and $script:started) {'OCI=CHANGED'}}
function Current-IDEs {
    if ($script:open) {$script:proc}
    elseif ($mode -eq 'busy' -or ($mode -eq 'retry' -and !$script:retried)) { [pscustomobject]@{Id=99} }
}
function Read-Host($prompt) {
    if ($prompt -like '*RETRY*') {$script:retried=$true; return 'RETRY'}
    $script:open=$true
    $script:proc=[pscustomobject]@{Id=81;Handle=100;ExitCode=0}
    Add-Member -InputObject $script:proc -MemberType ScriptMethod -Name WaitForExit -Value {$script:open=$false}
    if ($mode -eq 'no-role') {return 'N'}
    if ($mode -eq 'different' -and $script:started) {Set-Content $clientFile 'different'}
    'Y'
}
function Get-Client($proc) {
    if ($proc.Id -eq 81) {return $clientFile}
    if ($mode -eq 'wrong') {return $clientFile}
    $target
}
function Simulate-Start($info) {
    if ($info.EnvironmentVariables.ContainsKey('ALTORA_OCI_EXTENSIONS')) {throw 'inherited extensions'}
    $script:started=$true
    if (!$info.Arguments.Contains(('DEFAULTPREFPATH="{0}"' -f $defaults)) -or
        !$info.Arguments.Contains(('PREFPATH="{0}"' -f $prefs)) -or
        !$info.Arguments.Contains("Registry=$tag") -or
        $info.EnvironmentVariables['ALTORA_OCI_PROBE_DIR'] -ne $logDir -or
        $info.EnvironmentVariables.ContainsKey('ALTORA_OCI_TEST_PORT') -or
        $info.EnvironmentVariables.ContainsKey('ALTORA_OCI_LOCAL_ATTACH') -or $info.UseShellExecute) {throw 'flags'}
    $text=Get-Content (Join-Path $prefs 'NAME_PRIVATE/default.ini') -Raw
    if (!$text.Contains($target) -or $text.Contains($prevDll) -or $text.Contains('SECRET')) {throw 'profile'}
    if ((Get-ChildItem $defaults).Count) {throw 'defaults'}
    if ($locks.Count -lt 4) {throw 'guards'}
    if ($mode -eq 'added') {Put (Join-Path $personal 'new.ini') 'x'}
    Put (Join-Path $logDir 'p0-82.log') 'ATTACH main'
    $p=[pscustomobject]@{Id=82;HasExited=($mode -eq 'early');ExitCode=0}
    Add-Member -InputObject $p -MemberType ScriptMethod -Name WaitForExit -Value {$this.HasExited=$true}
    $p
}
'@
    $src=Get-Content -LiteralPath $Control -Raw
    # Compile the real Win32 helper but never call user32 on Linux.
    $errors=$null
    $tree=[Management.Automation.Language.Parser]::ParseInput($src,[ref]$null,[ref]$errors)
    if ($errors) {throw $errors}
    $init=$tree.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Initialize-Windows'},$true)
    . ([scriptblock]::Create($init.Extent.Text))
    Initialize-Windows
    # Read while an append handle is live. Do not consume a partial record.
    $reader=$tree.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Read-LiveLog'},$true)
    if (!$reader -or $reader.Extent.Text -notmatch '\[IO.FileShare\]::ReadWrite') {throw 'missing shared reader'}
    . ([scriptblock]::Create($reader.Extent.Text))
    $probeLog=Join-Path $base 'live.log'
    $writer=[IO.File]::Open($probeLog,'CreateNew','Write','ReadWrite')
    try {
        foreach ($part in "ATTACH main`nCALL OCISessionBegin mode=0 rc=0","`n") {
            $bytes=[Text.Encoding]::ASCII.GetBytes($part)
            $writer.Write($bytes,0,$bytes.Length)
            $writer.Flush()
            $expected=if ($part.Length -eq 1) {"ATTACH main`nCALL OCISessionBegin mode=0 rc=0`n"} else {"ATTACH main`n"}
            if ((Read-LiveLog $probeLog) -cne $expected) {throw 'live log framing'}
        }
    } finally {$writer.Dispose()}
    [IO.File]::Open($probeLog,'Open','ReadWrite','None').Dispose()
    Write-Host 'PASS live reader'
    $src=$src.Replace('[Diagnostics.Process]::Start($info)','Simulate-Start $info').Replace('(Get-Item -LiteralPath $client).VersionInfo.FileVersion',"'11.2.0.1.0'")
    $src=$src.Replace('$phase=''preflight''',($stub+"`n"+'$phase=''preflight'''))
    $src=$src.Replace('exit 1','return').Replace('    Note "STOP at','    Write-Host $_.Exception.Message $_.ScriptStackTrace; Note "STOP at')
    Set-Content $testFile $src
    foreach ($mode in 'busy','retry','admin','bad-temp','no-exe','old','x64','unexpected','success','wide','changed-template','duplicate','override','no-role','early','wrong','reg','added','different','tampered') {
        Put $ordinary 'SECRET'
        Put $clientFile 'Oracle'
        Put (Join-Path $program 'params.ini') $(if ($mode -eq 'override') {'PrefPath=change'} else {'# prefpath=ignored'})
        Put $ini $(if ($mode -eq 'changed-template') {'wrong'} elseif ($mode -eq 'duplicate') {"$prevDll $prevDll"} else {"Field=[$prevDll]"}) $(if ($mode -eq 'wide') {'Unicode'} else {'UTF8'})
        if ($mode -eq 'tampered') {Put (Join-Path $bundleCopy 'altora_oci_probe.dll') 'altered'}
        $pre=(Get-FileHash $ordinary).Hash
        $prior=(Get-FileHash $ini).Hash
        $trace=& $testFile 6>&1 | Out-String
        $report=@(Get-ChildItem $docs -Filter 'ALT-10-control*')
        if ($report.Count -ne 1) {throw 'report count'}
        $log=Get-Content -LiteralPath $report[0].FullName -Raw
        $expect=switch ($mode) {
            'success' {'PASS same'}
            'wide' {'PASS same'}
            'changed-template' {'STOP at previous'}
            'duplicate' {'STOP at previous'}
            'override' {'STOP at parameter'}
            'busy' {'IDE_RUNNING'}
            'retry' {'PASS same'}
            'admin' {'ELEVATED'}
            'bad-temp' {'TEMP_INVALID'}
            'old' {'IDE_VERSION'}
            'no-exe' {'IDE_NOT_FOUND'}
            'x64' {'WRONG_SHELL'}
            'unexpected' {'UNEXPECTED'}
            'no-role' {'STOP at baseline'}
            'early' {'STOP at test DLL'}
            'wrong' {'STOP at test DLL'}
            'reg' {'STOP at checking'}
            'added' {'STOP at checking'}
            'different' {'STOP at final'}
            'tampered' {'STOP at source'}
        }
        if ($mode -in 'early','wrong','success','wide' -and !$log.Contains('UNCHANGED monitored')) {throw "no postcheck: $mode $trace"}
        if ($mode -in 'busy','admin','bad-temp','old','no-exe','x64','unexpected' -and
            ($log -match 'READY|BEFORE|PROBE|GUARD' -or $log -notmatch 'line=[0-9]+')) {throw "preflight: $mode $trace"}
        if (!$log.Contains($expect) -or $log -match 'NAME_PRIVATE|SECRET|altora тест|123456789abc' -or
            $pre -ne (Get-FileHash $ordinary).Hash -or $prior -ne (Get-FileHash $ini).Hash) {throw "$mode $trace"}
        Remove-Item -LiteralPath $report[0].FullName
        Write-Host "PASS $mode"
    }
    # Suite runs exercise the same path as Windows, mocking only the Windows boundary.
    Copy-Item (Join-Path $Bundle 'altora_oci_probe.dll') $bundleCopy -Force
    Remove-Item -LiteralPath (Join-Path $env:APPDATA 'PLSQL Developer 15/Preferences/new.ini')
    $suiteStub=@'
function New-BlockView {[pscustomobject]@{Name='SECRET_map';Owner=0}}
function Set-BlockViewProcess($view,$pidNumber) {$view.Owner=$pidNumber}
function Show-BlockView($view,$pidNumber) {
    if (!$test.HasExited -or $script:standards -ne 2 -or $pidNumber -ne 82 -or $view.Owner -ne 82) {throw 'viewer order'}
    Write-Host 'VIEWER displayed'
}
function Close-BlockView($view) {Write-Host 'VIEWER cleared'}
function Initialize-Windows {}
function Find-PlainShortcut {'fake.lnk'}
function Test-Roles($proc) {return $true}
function Current-IDEs {
    if ($script:live -and !$script:live.HasExited) {
        $script:live
        if ($mode -eq 'extra' -and $scenario -eq 'INTERRUPT' -and $script:late) {[pscustomobject]@{Id=777}}
    }
}
function Fake-Process($number) {
    $p=[pscustomobject]@{Id=$number;Path=$ide;SessionId=$session;HasExited=$false;ExitCode=0}
    Add-Member -InputObject $p -MemberType ScriptMethod -Name WaitForExit -Value {
        param($wait)
        if ($this.Id -eq 80) {$this.HasExited=$true; return $true}
        if ($Sql -and $this.Id -eq 82 -and $null -eq $wait) {
            if ($server.HasExited -or $locks[0].SafeFileHandle.IsClosed) {throw 'SQL guards'}
            if ($mode -eq 'sql-diagnostic') {
                Add-Content (Join-Path $logDir 'p0-82.log') @(
                    'CALL OCIStmtPrepare session=3 stmt=2 exec=0 rows=0 kind=1 obj=1 func=0 reason=0 rc=0'
                    'CALL OCIStmtExecute session=3 stmt=2 exec=1 rows=0 rc=0'
                    'CALL OCIDefineByPos session=3 stmt=2 exec=1 rows=0 pos=1 dtype=2 bytes=-1 mode=0 reason=10 rc=-1'
                    'CALL OCIStmtPrepare session=3 stmt=3 exec=0 rows=0 kind=1 obj=1 func=2 reason=21 rc=-1'
                    'CALL OCIStmtPrepare session=3 stmt=5 exec=0 rows=0 kind=3 obj=0 func=15 block=1 action=5 routine=1 binds=0 features=48 reason=21 rc=-1'
                    'CALL OCIStmtExecute session=3 stmt=2 exec=2 rows=0 iters=0 offset=0 mode=16 snap=0 code=3 reason=3 rc=-1'
                    'CALL OCIBindByPos session=3 stmt=7 exec=0 rows=0 pos=1 dtype=2 bytes=24 mode=0 fields=5 reason=9 rc=-1'
                    'CALL OCIBindByName session=3 stmt=7 exec=0 rows=0 pos=0 dtype=3 bytes=4 mode=0 form=2 fields=1 reason=0 rc=0'
                    'CALL OCIBindByName session=3 stmt=7 exec=0 rows=0 pos=0 dtype=3 bytes=4 mode=0 form=SECRET fields=1 reason=6 rc=-1'
                    'CALL OCIBindByName session=3 stmt=7 exec=0 rows=0 pos=0 dtype=1 bytes=60 mode=0 fields=SECRET reason=7 rc=-1'
                    'CALL OCIStmtPrepare session=3 stmt=6 exec=0 rows=0 kind=3 obj=0 func=0 block=1 action=5 routine=SECRET binds=0 features=0 reason=21 rc=-1'
                    'CALL OCIStmtPrepare session=3 stmt=4 exec=0 rows=0 kind=1 obj=SECRET func=2 reason=21 rc=-1'
                    'CALL OCISessionEnd mode=0 session=3 rc=0'
                    'CALL OCIServerDetach mode=0 rc=0')
                $this.HasExited=$true
                return
            }
            Add-Content (Join-Path $logDir 'p0-82.log') @(
                'CALL OCIStmtExecute session=3 stmt=2 exec=1 rows=0 rc=0'
                'CALL OCIStmtFetch2 session=3 stmt=2 exec=1 rows=2 rc=0'
                'CALL OCIStmtFetch2 session=3 stmt=2 exec=1 rows=1 rc=100'
                'CALL OCISessionEnd mode=0 session=3 rc=0'
                'CALL OCIServerDetach mode=0 rc=0')
            $this.HasExited=$true
            return
        }
        if ($wait -eq 20000 -and $mode -eq 'late-stop') {
            $this.HasExited=$true
            $this.ExitCode=74
        }
        if ($wait -eq 1500) {
            $script:late=$true
            if ($mode -eq 'marker') {Put (Join-Path $logDir 'p0-82.log') 'wrong'}
        }
        if ($wait -eq 120000) {
            if ($mode -eq 'long-wait' -and !$script:waited) {
                $script:waited=$true
                return $false
            }
            if ($mode -eq 'long-wait' -and ($locks.Count -lt 4 -or $locks[0].SafeFileHandle.IsClosed)) {throw 'locks lost'}
            $this.HasExited=$true
        }
        return $this.HasExited
    }
    Add-Member -InputObject $p -MemberType ScriptMethod -Name Kill -Value {
        if ($this.Id -ne 82 -or $scenario -ne 'INTERRUPT') {throw 'unsafe'}
        $script:kills++
        $this.HasExited=$true
        $this.ExitCode=-1
    }
    $script:live=$p
    $p
}
function Open-PlainShortcut($path) {
    $script:standards++
    if ($mode -eq 'different-suite' -and $script:standards -eq 3) {Put $clientFile 'different'}
    Fake-Process 81
}
function Close-Dialog($proc) {
    if ($Sql -and $proc.Id -eq 82) {throw 'automatic SQL Window close'}
    $proc.HasExited=$true
}
function Read-Host($prompt) {
    if ($Sql -and $prompt -like 'Type READY*') {
        if ($mode -eq 'blocked') {return ''}
        return 'READY'
    }
    throw 'unexpected prompt'
}
function Get-Client($proc) {
    if ($proc.Id -eq 81 -or ($script:late -and $mode -eq 'swap')) {return $clientFile}
    $target
}
function Simulate-Start($info) {
    if ($info.EnvironmentVariables.ContainsKey('ALTORA_OCI_EXTENSIONS')) {throw 'inherited extensions'}
    $name=[IO.Path]::GetFileName($info.FileName)
    $vars=$info.EnvironmentVariables
    if ($InspectBlocks -and $name -eq 'plsqldev.exe') {
        if ($vars['ALTORA_OCI_BLOCK_MAP'] -cne 'SECRET_map') {throw 'viewer missing'}
    } elseif ($vars.ContainsKey('ALTORA_OCI_BLOCK_MAP')) {throw 'inherited viewer'}
    if ($Sql -and $name -in 'sql-check.exe','sql-text.exe','sql-v7.exe','plsqldev.exe') {
        if ($vars['ALTORA_OCI_PROTOCOL'] -ne '7' -or $vars['ALTORA_OCI_TEST_PORT'] -ne '41807' -or $vars['ALTORA_OCI_LOCAL_SESSION'] -ne '1' -or
            $vars['ALTORA_OCI_LOCAL_ATTACH'] -ne '1' -or $server.HasExited) {throw 'SQL flags'}
    } elseif ($vars.ContainsKey('ALTORA_OCI_TEST_PORT')) {throw 'port inherited'}
    if ($name -in 'altorad.exe','sql-check.exe','sql-text.exe','sql-v7.exe') {
        if (!$Sql -or $info.UseShellExecute -or !$info.CreateNoWindow -or !$info.RedirectStandardError -or
            !$info.RedirectStandardOutput -or $info.WorkingDirectory -ne $bin -or
            $info.FileName -ne (Join-Path $bin $name) -or !(Test-Path -LiteralPath $info.FileName)) {throw 'helper flags'}
        # Exercise real async pipes, timeouts, exit codes and cleanup on Linux.
        $info.FileName='/bin/sh'
        if ($name -eq 'altorad.exe') {
            if ($info.Arguments -ne '--port 0' -or $vars.ContainsKey('ALTORA_OCI_LOCAL_SESSION')) {throw 'server flags'}
            $command=switch ($mode) {
                'bad-ready' {'echo READY 65536'}
                'ready-zero' {'echo READY 0'}
                'ready-timeout' {':'}
                'ready-prefix' {'echo SECRET; echo READY 41807'}
                default {'echo READY 41807'}
            }
            $info.Arguments="-c `"$command; exec sleep 20`""
            $child=[System.Diagnostics.Process]::Start($info)
            $runningChecks.Server=$child.Id
            return $child
        }
        $textClient=$name -eq 'sql-text.exe'
        $exactClient=$name -eq 'sql-v7.exe'
        $expectedDir=[IO.Path]::GetFileNameWithoutExtension($name)+'-events'
        if ($info.Arguments -cne ('"'+$target+'"') -or
            $vars['ALTORA_OCI_PROBE_DIR'] -ne (Join-Path $work $expectedDir)) {throw 'SQL args'}
        if ($exactClient -and !$runningChecks['sql-text.exe']) {throw 'v7 order'}
        if ($textClient -and !$runningChecks['sql-check.exe']) {throw 'SQL check order'}
        $command=switch ($mode) {
            'sql-failed' {'echo PASS SQL x86; exit 1'}
            'sql-incomplete' {'echo PASS SQL x86; echo SECRET'}
            'sql-timeout' {'exec sleep 20'}
            'text-wrong-marker' {'echo PASS SQL x86'}
            default {if ($exactClient) {'echo PASS SQL exact x86'} elseif ($textClient) {'echo PASS SQL text x86'} else {'echo PASS SQL x86'}}
        }
        $info.Arguments="-c `"echo SECRET; echo SECRET >&2; $command`""
        $child=[System.Diagnostics.Process]::Start($info)
        $runningChecks[$name]=$child.Id
        $calls=@('CALL OCIBindByName session=1 stmt=2 exec=0 rows=0 rc=0',
                 'CALL OCIStmtFetch session=1 stmt=2 exec=1 rows=1 rc=100')
        if ($mode -eq 'sql-diagnostic') {
            $calls+='CALL OCIStmtPrepare session=1 stmt=3 exec=0 rows=0 kind=1 obj=1 func=0 reason=0 rc=0'
            $calls+='CALL OCIDefineByPos session=1 stmt=2 exec=1 rows=0 pos=2 dtype=3 bytes=4 mode=0 reason=0 rc=0'
        }
        if ($textClient) {
            $calls=@('CALL OCIDefineByPos session=1 stmt=2 exec=1 rows=0 pos=1 dtype=1 bytes=24 mode=0 reason=0 rc=0',
                     'CALL OCIStmtFetch2 session=1 stmt=2 exec=1 rows=1 rc=0')
        }
        if ($mode -eq 'sql-unsafe' -or ($textClient -and $mode -eq 'text-unsafe')) {$calls+='CALL OCIStmtFetch SECRET'}
        Put (Join-Path $vars['ALTORA_OCI_PROBE_DIR'] ("p0-"+$child.Id+'.log')) $calls
        return $child
    }
    if ($Lifecycle -and $info.Arguments -like '*" lifecycle') {
        if ($info.EnvironmentVariables['ALTORA_OCI_LOCAL_SESSION'] -ne '1' -or
            $info.EnvironmentVariables['ALTORA_OCI_LOCAL_ATTACH'] -ne '1') {throw 'control flags'}
        $logs=@('CALL OCISessionBegin mode=0 rc=0','CALL OCISessionEnd mode=0 rc=0','CALL OCIServerDetach mode=0 rc=0')*2
        $logs+=@('CALL OCIServerVersion type=3 bytes=64 rc=0','CALL OCIServerRelease type=8 bytes=64 rc=0')*2
        $logs+=@('CALL OCIHandleFree type=1 rc=0')*6
        if ($mode -eq 'bad-control') {$logs=@('not complete')}
        Put (Join-Path $logDir 'p0-80.log') $logs
        return (Fake-Process 80)
    }
    if (($info.Arguments -like '* UserId=altora/test@127.0.0.1:1/ALTORA_P0') -ne ($scenario -eq 'ERROR' -or $Lifecycle) -or
        $info.EnvironmentVariables.ContainsKey('ALTORA_OCI_LOCAL_ATTACH') -ne $Lifecycle.IsPresent -or
        $info.EnvironmentVariables.ContainsKey('ALTORA_OCI_LOCAL_SESSION') -ne $Lifecycle.IsPresent -or
        !$info.Arguments.Contains("Registry=$tag") -or $locks.Count -lt 4 -or $script:used -contains $tag) {throw 'flags'}
    $script:used+=@($tag)
    $event='ATTACH main'
    if ($Sql) {
        $event+="`r`nCALL OCISessionBegin mode=0 session=3 rc=0`r`nCALL OCIServerVersion type=3 bytes=64 rc=0"
        if ($mode -eq 'sql-blocked-login') {
            $event="ATTACH main`nCALL OCISessionBegin mode=0 session=0 rc=-1`nCALL_ERROR OCISECRET"
        }
        if ($mode -eq 'sql-diagnostic') {
            $event+="`nCALL OCIStmtPrepare session=3 stmt=1 exec=0 rows=0 kind=1 obj=1 func=3 reason=21 rc=-1"
        }
        if ($mode -eq 'sql-partial') {
            $event+="`nCALL OCIAttrGet type=4 attr=99 session=3 stmt=1 exec=0 rows=0 rc=-1`nCALL OCIAttrGet SECRET"
        }
    } elseif ($Lifecycle) {
        $event+=[Environment]::NewLine+'CALL OCISessionBegin mode=0 rc=0'+[Environment]::NewLine
        if ($mode -eq 'partial') {$event+='CALL_ERROR OCIStmtPrepare2'}
        elseif ($mode -in 'stop-stub','late-stop') {$event+='CALL_STOP OCIPStreamRead'}
        else {
            if ($mode -eq 'double') {$event+="CALL OCISessionBegin mode=0 rc=0`nCALL OCISessionEnd mode=0 rc=0`n"}
            if ($mode -in 'lifecycle','multiple','unsafe') {$event+="CALL OCIServerVersion type=3 bytes=64 rc=0`n"}
            if ($mode -eq 'multiple') {
                $event+="CALL_ERROR OCIStmtPrepare`nCALL OCIAttrGet type=3 attr=99 rc=-1`nCALL_ERROR OCIStmtPrepare`n"
            }
            if ($mode -eq 'unsafe') {$event+="CALL_ERROR OCISECRET`nCALL OCIAttrGet SECRET`n"}
            if ($mode -eq 'short') {$event+="CALL OCIServerRelease type=8 bytes=3 rc=1`n"}
            if ($mode -eq 'legacy') {$event+="CALL_ERROR oexec`n"}
            if ($mode -eq 'null-ref') {$event+="CALL_NULL_REF OCIRefIsNull`n"}
            $event+="CALL OCISessionEnd mode=0 rc=0`nCALL OCIServerDetach mode=0 rc=0"
        }
    }
    if ($scenario -eq 'ERROR') {
        $event+=[Environment]::NewLine+$trace05
        if ($mode -in 'bad-refusal','long-wait') {$event=$event.Replace('mode=0 rc=-1','mode=0 rc=0')}
        if ($mode -eq 'drift') {Put (Join-Path $personal 'new.ini') 'change'}
    }
    Put (Join-Path $logDir 'p0-82.log') $event
    $ideTest=Fake-Process 82
    if ($mode -in 'stop-stub','sql-blocked-login') {$ideTest.HasExited=$true; $ideTest.ExitCode=74}
    $ideTest
}
$script:live=$null
$script:standards=0
$script:kills=0
$script:used=@()
$script:late=$false
'@
    $trace05=Get-Content -LiteralPath "$PSScriptRoot/../../docs/oci/traces/0.5.0.txt" -Raw
    $src=$src.Replace('$phase=''preflight''',($suiteStub+"`n"+'$phase=''preflight'''))
    $src=$src.Replace("Note 'End of suite'",'Note "End of suite | tests: killed=$script:kills ordinary=$script:standards profiles=$($script:used.Count)"')
    Set-Content $testFile $src
    foreach ($mode in 'success-suite','swap','extra','marker','bad-refusal','different-suite','long-wait','drift') {
        Put $clientFile 'Oracle'
        $trace=& $testFile -Suite 6>&1 | Out-String
        $report=@(Get-ChildItem $docs -Filter 'ALT-10-suite*')
        if ($report.Count -ne 1) {throw 'suite report count'}
        $log=Get-Content -LiteralPath $report[0].FullName -Raw
        if ($mode -eq 'success-suite') {
            if (!$log.Contains('PASS SUITE 3/3') -or !$log.Contains('killed=1 ordinary=4 profiles=3') -or
                [regex]::Matches($log,'UNCHANGED ').Count -ne 3) {throw "$mode $trace"}
        } else {
            $expected=switch ($mode) {
                'swap' {'NOT_OWNED'}
                'extra' {'WRONG_IDE'}
                'marker' {'NOT_OWNED'}
                'bad-refusal' {'UNEXPECTED_ATTACH'}
                'long-wait' {'UNEXPECTED_ATTACH'}
                'different-suite' {'CLIENT_CHANGED'}
                'drift' {'PROFILE_CHANGED'}
            }
            if ($mode -eq 'long-wait' -and !$log.Contains('UNCHANGED ERROR')) {throw 'postcheck missing after timeout'}
            if (!$log.Contains("code=$expected ") -or $log.Contains('PASS SUITE') -or !$log.Contains('killed=0')) {throw "$mode $trace"}
        }
        if ($log -match 'NAME_PRIVATE|SECRET|altora тест|123456789abc|127\.0\.0\.1|altora/test') {throw 'suite leak'}
        Remove-Item -LiteralPath $report[0].FullName
        Write-Host "PASS suite $mode"
    }
    foreach ($mode in 'lifecycle','partial','bad-control','stop-stub','late-stop','legacy','null-ref','double','multiple','unsafe','short','no-version') {
        $trace=& $testFile -Lifecycle 6>&1 | Out-String
        $report=@(Get-ChildItem $docs -Filter 'ALT-11-session*')
        if ($report.Count -ne 1) {throw 'lifecycle report count'}
        $log=Get-Content -LiteralPath $report[0].FullName -Raw
        if ($log -match 'NAME_PRIVATE|SECRET|altora тест|123456789abc|127\.0\.0\.1|altora/test') {throw 'leak'}
        if ($mode -eq 'bad-control') {
            if ($log -notmatch 'code=SELF_TEST' -or $log -match 'PROBE exact') {throw $trace}
        } elseif ($mode -in 'stop-stub','late-stop') {
            $reason=if ($mode -eq 'stop-stub') {'LOAD_NOT_CONFIRMED'} else {'UNEXPECTED_EXIT'}
            if (!$log.Contains("code=$reason ") -or !$log.Contains('AFTER LIFECYCLE ordinary shortcut') -or
                !$log.Contains('AFTER failure | same Oracle path and SHA256') -or
                $log.Contains('PASS LIFECYCLE') -or $log -notmatch 'STOP at' -or $log -match 'PASS IDE' -or
                !$log.Contains('first unsupported or failed | OCIPStreamRead') -or
                !$log.Contains('UNCHANGED LIFECYCLE')) {throw $trace}
        } else {
            if (!$log.Contains('PASS standalone') -or !$log.Contains('PASS LIFECYCLE') -or
                !$log.Contains('UNCHANGED LIFECYCLE') -or !$log.Contains('End of session check')) {throw $trace}
            $unsupported=@{partial='OCIStmtPrepare2';legacy='oexec';'null-ref'='OCIRefIsNull'}[$mode]
            if ($unsupported -and (!$log.Contains('PARTIAL IDE') -or $log.Contains('PASS IDE') -or
                !$log.Contains("first unsupported or failed | $unsupported") -or
                !$log.Contains("first after begin | $unsupported"))) {throw $trace}
            if ($mode -eq 'double' -and !$log.Contains('first after begin | OCISessionBegin')) {throw $trace}
            if ($mode -eq 'lifecycle' -and (!$log.Contains('PASS IDE') -or !$log.Contains('complete=1 truncated=0'))) {throw $trace}
            if ($mode -ne 'lifecycle' -and (!$log.Contains('PARTIAL IDE') -or $log.Contains('PASS IDE'))) {throw $trace}
            if ($mode -eq 'multiple' -and ($log -notlike '*step 2 | CALL OCIServerVersion*step 3 | CALL_ERROR OCIStmtPrepare*step 4 | CALL OCIAttrGet*step 5 | CALL_ERROR OCIStmtPrepare*steps=7 failures=3 skipped=0*' -or
                $log -notlike '*IDE attribute | type=3 attr=99*')) {throw $trace}
            if ($mode -eq 'unsafe' -and !$log.Contains('skipped=2')) {throw $trace}
            if ($mode -eq 'short' -and !$log.Contains('complete=0 truncated=1')) {throw $trace}
        }
        Remove-Item -LiteralPath $report[0].FullName
        Write-Host "PASS $mode"
    }
    $rejected=$false
    try {& $testFile -Sql} catch {$rejected=$_.Exception.Message -like 'Use -Lifecycle -Sql*'}
    if (!$rejected) {throw 'SQL requires Lifecycle'}
    $rejected=$false
    try {& $testFile -Lifecycle -InspectBlocks} catch {$rejected=$_.Exception.Message -like 'Use -Lifecycle -Sql*'}
    if (!$rejected) {throw 'InspectBlocks requires SQL'}
    $short=$src.Replace('$line.Wait(15000)','$line.Wait(1000)').Replace('$child.WaitForExit(30000)','$child.WaitForExit(1000)')
    Set-Content $testFile $short
    foreach ($mode in 'sql','sql-diagnostic','sql-partial','sql-blocked-login','blocked','bad-ready','ready-zero','ready-prefix','ready-timeout',
        'sql-failed','sql-incomplete','sql-timeout','sql-unsafe','text-wrong-marker','text-unsafe',
        'tamper-server','tamper-client','tamper-text','tamper-v7') {
        foreach ($file in 'altorad.exe','sql-check.exe','sql-text.exe','sql-v7.exe') {Copy-Item (Join-Path $Bundle $file) $bundleCopy -Force}
        if ($mode -eq 'tamper-server') {Put (Join-Path $bundleCopy 'altorad.exe') 'altered'}
        if ($mode -eq 'tamper-client') {Put (Join-Path $bundleCopy 'sql-check.exe') 'altered'}
        if ($mode -eq 'tamper-v7') {Put (Join-Path $bundleCopy 'sql-v7.exe') 'altered'}
        if ($mode -eq 'tamper-text') {Put (Join-Path $bundleCopy 'sql-text.exe') 'altered'}
        $runningChecks=@{}
        $inspect=$mode -in 'sql-diagnostic','blocked'
        $trace=& $testFile -Lifecycle -Sql -InspectBlocks:$inspect 6>&1 | Out-String
        if ($trace.Contains('VIEWER displayed') -ne ($mode -eq 'sql-diagnostic') -or
            $trace.Contains('VIEWER cleared') -ne $inspect) {throw "Viewer lifecycle $mode $trace"}
        $report=@(Get-ChildItem $docs -Filter 'ALT-6-session-*.txt')
        if ($report.Count -ne 1) {throw 'SQL report count'}
        $log=Get-Content -LiteralPath $report[0].FullName -Raw
        foreach ($number in $runningChecks.Values) {
            if (Get-Process -Id $number -ErrorAction SilentlyContinue) {throw 'helper still running'}
        }
        if ($env:ALTORA_OCI_TEST_PORT -ne '54321' -or $trace -match 'SECRET' -or
            $log -match 'NAME_PRIVATE|SECRET|altora тест|123456789abc|127\.0\.0\.1|altora/test|PASS SQL Window|&delta|41807' -or
            !$log.Contains('PASS standalone')) {throw "$mode $trace"}
        if ($runningChecks.Server -and (!$log.Contains('UNCHANGED LIFECYCLE') -or
            !$log.Contains('AFTER LIFECYCLE ordinary shortcut'))) {throw "SQL postcheck $mode $trace"}
        if ($mode -eq 'tamper-v7' -and $runningChecks['sql-v7.exe']) {throw 'altered client started'}
        if ($mode -eq 'tamper-text' -and $runningChecks['sql-text.exe']) {throw 'altered client started'}
        if ($mode -in 'sql','sql-diagnostic','sql-blocked-login','sql-partial','blocked') {
            if ($log -notlike '*SQL x86 step 2 | CALL OCIStmtFetch*PASS SQL x86*SQL text x86 step 1 | CALL OCIDefineByPos*PASS SQL text x86*') {
                throw "SQL checks $mode $trace"
            }
        }
        if ($mode -eq 'sql-blocked-login') {
            if (!$log.Contains('code=LOAD_NOT_CONFIRMED') -or !$log.Contains('first unsupported or failed | OCISessionBegin') -or
                !$log.Contains('failures=1 skipped=1') -or $log.Contains('PASS IDE')) {throw $trace}
        } elseif ($mode -eq 'sql-diagnostic') {
            foreach ($expected in @(
                'SQL x86 step 4 | CALL OCIDefineByPos',
                'IDE SQL | before-ready SELECT DUAL SYSDATE SYNTAX count=1',
                'IDE SQL | after-ready SELECT DUAL SYS_CONTEXT SYNTAX count=1',
                'IDE SQL | after-ready SELECT DUAL NONE OK count=1',
                'IDE idle | through log line=4',
                'pos=1 dtype=2 bytes=-1 mode=0 reason=10 rc=-1',
                'IDE reason | before-ready OCIStmtPrepare SYNTAX count=1',
                'IDE reason | after-ready OCIStmtPrepare SYNTAX count=2',
                'IDE block | stmt=5 after-ready BEGIN CALL DBMS_OUTPUT_ENABLE binds=0 features=48 SYNTAX',
                'IDE reason | after-ready OCIStmtExecute UNSUPPORTED count=1',
                'IDE reason | after-ready OCIDefineByPos SIZE count=1',
                'IDE reason | after-ready OCIBindByPos TYPE count=1',
                'pos=1 dtype=2 bytes=24 mode=0 fields=5 reason=9 rc=-1',
                'pos=0 dtype=3 bytes=4 mode=0 form=2 fields=1 reason=0 rc=0',
                'failures=6 skipped=4','PARTIAL IDE','PASS LIFECYCLE')) {
                if (!$log.Contains($expected)) {throw "Missing $expected in diagnostic report"}
            }
        } elseif ($mode -in 'sql','sql-partial','blocked') {
            if ($log -notlike '*PASS SQL text x86*PASS SQL exact x86*PROBE exact*') {throw "$mode $trace"}
            if ($mode -eq 'blocked') {
                if (!$log.Contains('code=WINDOW_BLOCKED') -or $log.Contains('IDE idle')) {throw $trace}
            } else {
                $limit=if ($mode -eq 'sql') {3} else {5}
                if (!$log.Contains("IDE idle | through log line=$limit") -or
                    !$log.Contains("log line=$($limit+1) | CALL OCIStmtExecute") -or
                    !$log.Contains('session=3 stmt=2 exec=1 rows=1 rc=100') -or
                    !$log.Contains('begin=1 end=1 detach=1') -or !$log.Contains('PASS LIFECYCLE') -or
                    !$log.Contains('SQL Window | verify results') -or !$trace.Contains('ALT-6-window.sql') -or
                    !$trace.Contains('ALT-7-window.sql')) {throw "$mode $trace"}
                if ($mode -eq 'sql-partial') {
                    if (!$log.Contains('IDE attribute | type=4 attr=99') -or !$log.Contains('failures=1 skipped=1') -or
                        !$log.Contains('PARTIAL IDE')) {throw $trace}
                } elseif (!$log.Contains('failures=0 skipped=0') -or !$log.Contains('PASS IDE')) {throw $trace}
            }
        } else {
            $code=switch -Wildcard ($mode) {
                'tamper-*' {'INTEGRITY'}
                '*ready*' {'SERVER_STARTUP'}
                '*-unsafe' {'SQL_TRACE'}
                default {'SQL_CHECK'}
            }
            $numericPassed=$mode -in 'tamper-text','tamper-v7','text-wrong-marker','text-unsafe'
            if (!$log.Contains("code=$code ") -or $log.Contains('PASS SQL x86') -ne $numericPassed -or
                $log.Contains('PASS SQL text x86') -ne ($mode -eq 'tamper-v7') -or
                $log -match 'PROBE exact|PASS SQL exact x86|PASS LIFECYCLE') {throw "$mode $trace"}
        }
        Remove-Item -LiteralPath $report[0].FullName
        Write-Host "PASS $mode"
    }
} finally {
    $env:ALTORA_OCI_EXTENSIONS,$env:ALTORA_OCI_BLOCK_MAP,$env:ALTORA_OCI_TEST_PORT,$env:APPDATA,$env:LOCALAPPDATA,$env:TEMP,${env:ProgramFiles(x86)}=$old
    if (Test-Path $base) {Remove-Item -LiteralPath $base -Recurse -Force}
}
