# Synthetic filesystem only. Run with pwsh on Linux.
$ErrorActionPreference='Stop'
$root=Join-Path ([IO.Path]::GetTempPath()) ('altora profile '+[guid]::NewGuid())
$scriptPath=Join-Path $root 'Inspect-AltoraProfiles.ps1'
$old=@($env:APPDATA,$env:LOCALAPPDATA,$env:TEMP,${env:ProgramFiles(x86)})
function Put($name,$value,$encoding='UTF8') {
    $file=Join-Path $root $name
    [void](New-Item -ItemType Directory -Force -Path (Split-Path $file))
    Set-Content -LiteralPath $file -Value $value -Encoding $encoding
}
try {
    [void](New-Item -ItemType Directory -Path $root)
    Copy-Item "$PSScriptRoot/Inspect-AltoraProfiles.ps1" $scriptPath
    $env:APPDATA=Join-Path $root 'data'
    $env:LOCALAPPDATA=Join-Path $root 'local'
    ${env:ProgramFiles(x86)}=Join-Path $root 'program'
    $env:TEMP=Join-Path $root 'temp'
    $personal='data/PLSQL Developer 15/Preferences/PRIVATE_NAME/default.ini'
    Put $personal "[Preferences]`nOCI Library=`nPassword=SECRET_123"
    Put 'program/PLSQL Developer 15/Preferences/Default/Default.ini' 'OCIDLL=C:\PRIVATE_NAME\oci.dll'
    Put 'program/PLSQL Developer 15/params.ini' "DefaultPrefPath=PRIVATE_NAME`n# prefpath=ignore" UTF8BOM
    Put 'temp/AltoraP0abcdefabcdef/Preferences/PRIVATE_NAME/default.ini' 'OCIDLL=D:\builds\windows\altoradb-oci-p0-0.1.0-windows-x86\altora_oci_probe.dll' Unicode
    Put 'temp/AltoraP012345678abcd/Preferences/PRIVATE_NAME/default.ini' 'OCIDLL=C:\PRIVATE_NAME\Temp\AltoraP012345678abcd\bin\altora_oci_probe.dll'
    Put 'temp/AltoraP012345678abcd/Preferences/PRIVATE_NAME/user.prefs' 'History=SECRET_123'
    Put 'temp/AltoraP012345678abcd/Preferences/PRIVATE_NAME/extra.ini' 'OCI=C:\PRIVATE_NAME\oci.dll'
    Put 'temp/AltoraP0bad/Preferences/PRIVATE_NAME/default.ini' 'OCIDLL=SECRET_123'
    $before=(Get-FileHash -LiteralPath (Join-Path $root $personal)).Hash
    & $scriptPath
    $first=@(Get-ChildItem $root -Filter 'ALT-10-*.txt')
    if ($first.Count -ne 1) {throw 'report missing'}
    $s=Get-Content $first[0].FullName -Raw
    foreach ($part in 'personal default.ini blank','installed default.ini oracle','temp default.ini bundle key=ocidll','temp default.ini per-run','params defaultprefpath','tempProfiles=2','NO LAUNCH') {
        if (!$s.Contains($part)) {throw "missing $part"}
    }
    if ($s -match 'PRIVATE_NAME|SECRET_123|abcdef|12345678|C:\\|D:\\|altora profile') {throw 'leak'}
    if ($before -ne (Get-FileHash -LiteralPath (Join-Path $root $personal)).Hash) {throw 'changed'}
    Put $personal 'OCIDLL=D:\x\AltoraP012345678abcd\bin\altora_oci_probe.dll' Unicode
    & $scriptPath
    $both=@(Get-ChildItem $root -Filter 'ALT-10-*.txt')
    if ($both.Count -ne 2 -or !(Select-String -Path $both.FullName -SimpleMatch 'personal default.ini per-run key=ocidll')) {throw 'lost evidence'}
    Write-Host 'PASS profile inventory, UTF16, classification, privacy, no overwrite'
} finally {
    $env:APPDATA,$env:LOCALAPPDATA,$env:TEMP,${env:ProgramFiles(x86)}=$old
    Remove-Item -LiteralPath $root -Force -Recurse
}
