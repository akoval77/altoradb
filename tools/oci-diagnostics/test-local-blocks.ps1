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
$notes=[Collections.Generic.List[string]]::new()
$answers=[Collections.Generic.Queue[string]]::new()
function Read-Host($prompt) {$answers.Dequeue()}
function Note([string]$message) {$notes.Add($message)}
# Compile the embedded reader and scanner. Substitute only the native UI.
function Add-Type($ReferencedAssemblies,$TypeDefinition) {
    $source=$TypeDefinition.Substring(0,$TypeDefinition.IndexOf('public sealed class AltoraBlockWindow'))
    $source=$source.Replace('using System.Windows.Forms;','')+@'
public static class AltoraBlockWindow {
    public static List<uint> Shown=new List<uint>();
    public static string Display(MemoryMappedViewAccessor map,long offset,uint number) {
        char[] temporary=null;
        string shape=AltoraBlockReader.Read(map,offset,number,delegate(char[] chars,int length) {
            if (length<1 || chars[length]!=0) throw new Exception("Invalid window text");
            for (int i=0;i<length;++i)
                if (chars[i]==0 || (chars[i]=='\n' && (i==0 || chars[i-1]!='\r')))
                    throw new Exception("Invalid window line breaks");
            temporary=chars;
            Shown.Add(number);
        });
        foreach (char c in temporary) if (c!=0) throw new Exception("Temporary text retained");
        return shape;
    }
}
'@
    if ($PSVersionTable.PSEdition -eq 'Core') {
        $options=[Microsoft.CodeAnalysis.CSharp.CSharpParseOptions]::Default.WithLanguageVersion(
            [Microsoft.CodeAnalysis.CSharp.LanguageVersion]::CSharp5)
        $tree=[Microsoft.CodeAnalysis.CSharp.CSharpSyntaxTree]::ParseText($TypeDefinition,$options)
        if (@($tree.GetDiagnostics()).Count) {throw 'Invalid C# 5 syntax'}
        Microsoft.PowerShell.Utility\Add-Type -TypeDefinition $source -CompilerOptions '/langversion:5'
    } else {
        Microsoft.PowerShell.Utility\Add-Type -TypeDefinition $source -ReferencedAssemblies System.dll,System.Core.dll
    }
}
function Set-Slot([int]$number,[byte[]]$bytes) {
    $offset=16+($number-4000)*(8+65536)
    $mem.Write(($offset+4),[int]$bytes.Length)
    $mem.WriteArray(($offset+8),$bytes,0,$bytes.Length)
}
function Assert-Shape([string]$sql,[string]$expected) {
    Set-Slot 4000 ([Text.Encoding]::UTF8.GetBytes($sql))
    $shape=Open-BlockWindow $mem 16 4000
    if ($shape -isnot [string] -or $shape -cne $expected) {throw "Expected shape $expected"}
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
    Set-Slot 4249 ([Text.Encoding]::UTF8.GetBytes(@'
declare LOCAL_TEST_PRIVATE number;
begin
  if :private=636723 then SYS /*x*/ . dbms_output.enable(:PRIVATE); end if;
  dbms_output.get_line(:secret, LOCAL_TEST_PRIVATE);
exception when others then null; end;
'@))
    Set-Slot 4000 ([Text.Encoding]::UTF8.GetBytes("begin sys.dbms_output.get_lines(:98765,:private); end;"))
    Set-Slot 4150 ([Text.Encoding]::UTF8.GetBytes("begin q'[LOCAL_TEST_PRIVATE'"))
    foreach ($value in '4000 4000','4000 1','4000 4001 4002','no','4249 4000','','4150') {
        $answers.Enqueue($value)
    }
    $messages=@(1..3 | ForEach-Object {Show-BlockView $view 789 *>&1})
    $expected=@(
        'IDE structure | stmt=4249 DECLARE ID1 NUMBER SEMI BEGIN IF B1 EQ LIT_NUM THEN SYS.DBMS_OUTPUT.ENABLE LP B1 RP SEMI END IF SEMI DBMS_OUTPUT.GET_LINE LP B2 COMMA ID1 RP SEMI EXCEPTION WHEN OTHERS THEN LIT_NULL SEMI END SEMI'
        'IDE structure | stmt=4000 BEGIN SYS.DBMS_OUTPUT.GET_LINES LP B1 COMMA B2 RP SEMI END SEMI'
        'IDE structure | stmt=4150 UNKNOWN'
    )
    if (($messages -join ' ') -match 'PRIVATE|636723|98765|SECRET|DBMS_OUTPUT' -or
        ($notes -join '|') -cne ($expected -join '|') -or
        ([AltoraBlockWindow]::Shown -join ' ') -ne '4249 4000 4150' -or $answers.Count) {throw 'Invalid selection'}

    Assert-Shape @'
begin -- dbms_output.enable(:private)
  dbms_output.disable;
  :SECRET := 'path C:\SECRET'' dbms_output.enable' || q'{x' DBMS_OUTPUT.GET_LINES(:private,:private)}';
  :"secret" := nq'<a'' -- private>' || N'x''y' || q'!a' ; dbms_output.enable(:private)!';
  :secret := .756E+78d + 76.4 - 43453;
end;
'@ 'BEGIN DBMS_OUTPUT.DISABLE SEMI B1 ASSIGN LIT_STR CONCAT LIT_STR SEMI B2 ASSIGN LIT_STR CONCAT LIT_STR CONCAT LIT_STR SEMI B1 ASSIGN LIT_NUM PLUS LIT_NUM MINUS LIT_NUM SEMI END SEMI'
    Assert-Shape 'begin geterr(); dbms_output.GETERR; private.dbms_output.enable; "dbms_output".disable; end;' `
        'BEGIN ID1 LP RP SEMI ID2 DOT ID1 SEMI ID3 DOT ID2 DOT ID4 SEMI ID5 DOT ID6 SEMI END SEMI'
    Assert-Shape 'begin dbms_output.enable disable; dbms_output.enable_x; dbms_output."GET_LINE"; end;' `
        'BEGIN ID1 DOT ID2 ID3 SEMI ID1 DOT ID4 SEMI ID1 DOT ID5 SEMI END SEMI'
    Assert-Shape ('begin'+(' ;'*511)) ('BEGIN'+(' SEMI'*511))
    Assert-Shape 'begin "a""b" := FALSE; dbms_output.enable(private=>:"x""y"); end;' `
        'BEGIN ID1 ASSIGN LIT_BOOL SEMI DBMS_OUTPUT.ENABLE LP ID2 NAMED B1 RP SEMI END SEMI'
    $wide=[char]0x416
    Assert-Shape "begin ${wide}x := nq'${wide}PRIVATE''${wide}' || '$( [char]::ConvertFromUtf32(0x1F44D) )'; end;" `
        'BEGIN ID1 ASSIGN LIT_STR CONCAT LIT_STR SEMI END SEMI'
    foreach ($bad in "begin 'private","begin /* private",'begin "private','begin :"private',
        "begin nq'[x' if private","begin :","begin @private","begin 42e+","select private",
        ("begin "+(';'*512))) {
        Assert-Shape $bad 'UNKNOWN'
    }
    Assert-Shape ("begin /*"+('x'*65514)+"*/ null; end; ") 'BEGIN LIT_NULL SEMI END SEMI'
    foreach ($badByte in 0,255) {
        Set-Slot 4000 ([Text.Encoding]::ASCII.GetBytes('LOCAL_TEST_PRIVATE')+[byte]$badByte)
        try {Open-BlockWindow $mem 16 4000} catch {
            if ($_.Exception.ToString() -match 'PRIVATE|DecoderFallback|\[FF\]') {throw 'Unsafe exception'}
            continue
        }
        throw 'Invalid encoding accepted'
    }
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
