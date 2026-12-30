# Linux pwsh or Windows PowerShell. No GUI and no real SQL.
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'local-blocks.ps1')
$capacity=16+250*(8+65536)
if ($env:OS -eq 'Windows_NT') {
    $view=New-BlockView
} else {
    # .NET on Unix supports anonymous sections only.
    $section=[IO.MemoryMappedFiles.MemoryMappedFile]::CreateNew([NullString]::Value,$capacity)
    $view=[pscustomobject]@{Section=$section;Memory=$section.CreateViewAccessor()}
    $view.Memory.Write(0,[int]0x414C5431)
}
$mirror=$view.Section.CreateViewAccessor()
$shown=[Collections.Generic.List[uint32]]::new()
$answers=[Collections.Generic.Queue[string]]::new()
function Read-Host($prompt) {$answers.Dequeue()}
function Open-BlockWindow($memory,[long]$offset,[uint32]$number) {
    if ($memory.ReadUInt32($offset) -ne $number) {throw 'Incorrect block'}
    $shown.Add($number)
}
function Assert-Rejected([scriptblock]$operation) {
    try {& $operation} catch {return}
    throw 'Invalid input accepted'
}
try {
    $mem=$view.Memory
    if ($mem.Capacity -ne $capacity) {throw 'Invalid capacity'}
    Set-BlockViewProcess $view 789
    Assert-Rejected {Set-BlockViewProcess $view 790}
    Assert-Rejected {Show-BlockView $view 790}
    $mem.Write(8,[int]251)
    Assert-Rejected {Show-BlockView $view 789}
    $mem.Write(8,[int]250)
    $mem.Write(12,[int]1)
    for ($i=0; $i -lt 250; $i++) {
        $offset=16+$i*(8+65536)
        $mem.Write($offset,[uint32](4000+$i))
        $mem.Write(($offset+4),[int]65536)
        $mem.WriteArray(($offset+8),[Text.Encoding]::ASCII.GetBytes('LOCAL_TEST_PRIVATE'),0,18)
    }
    $mem.Write(($capacity-1),[byte]42)
    $mem.Write(($offset+4),[int]65537)
    Assert-Rejected {Show-BlockView $view 789}
    $mem.Write(($offset+4),[int]65536)
    $mem.Write($offset,[uint32]4000)
    Assert-Rejected {Show-BlockView $view 789}
    $mem.Write($offset,[uint32]4249)
    foreach ($value in '4000 4000','4000 1','4000 4001 4002','no','4249 4000','','4150') {
        $answers.Enqueue($value)
    }
    $messages=@(1..3 | ForEach-Object {Show-BlockView $view 789 *>&1})
    if (($messages -join ' ') -match 'LOCAL_TEST_PRIVATE' -or
        ($shown -join ' ') -ne '4249 4000 4150' -or $answers.Count) {throw 'Invalid selection'}
} finally {
    try {
        Close-BlockView $view
        $buffer=[byte[]]::new($capacity)
        if ($mirror.ReadArray(0,$buffer,0,$capacity) -ne $capacity -or
            [Convert]::ToBase64String($buffer) -cmatch '[^A=]') {
            throw 'Block section not cleared'
        }
    } finally {$mirror.Dispose()}
}
'Local block view tests passed'
