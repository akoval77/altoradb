# Embedded into Test-AltoraIsolation.ps1. No application file backs this mapping.
# Layout matches local-blocks.h. Only the IDE named in the header may append.
function New-BlockView {
    $name='Local\AltoraBlock'+[guid]::NewGuid().ToString('N')
    $sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $acl=[IO.MemoryMappedFiles.MemoryMappedFileSecurity]::new()
    $acl.SetSecurityDescriptorSddlForm("D:P(A;;GA;;;$sid)")
    $section=[IO.MemoryMappedFiles.MemoryMappedFile]::CreateNew(
        $name,(16+250*(8+65536)),'ReadWrite','None',$acl,'None')
    $memory=$null
    try {
        $memory=$section.CreateViewAccessor()
        $memory.Write(0,[int]0x414C5431)
        [pscustomobject]@{Name=$name;Section=$section;Memory=$memory}
    } catch {
        if ($memory) {$memory.Dispose()}
        $section.Dispose()
        throw
    }
}
function Set-BlockViewProcess($view,[int]$pidNumber) {
    if ($pidNumber -le 0 -or $view.Memory.ReadInt32(4) -ne 0) {throw 'Invalid block viewer process'}
    $view.Memory.Write(4,$pidNumber)
}
function Close-BlockView($view) {
    if (!$view) {return}
    try {
        $zero=[byte[]]::new(65536)
        $memory=$view.Memory
        for ($i=0; $i -lt $memory.Capacity; $i+=$zero.Length) {
            $memory.WriteArray($i,$zero,0,[Math]::Min($zero.Length,[int]($memory.Capacity-$i)))
        }
    } finally {
        try {$view.Memory.Dispose()} finally {$view.Section.Dispose()}
    }
}
function Open-BlockWindow($memory,[long]$offset,[uint32]$number) {
    # Never pass SQL through PowerShell strings, streams, transcription or Add-Type.
    if (!('AltoraBlockWindow' -as [type])) {
        Add-Type -ReferencedAssemblies System.dll,System.Core.dll,System.Drawing.dll,System.Windows.Forms.dll -TypeDefinition @'
using System;
using System.IO.MemoryMappedFiles;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

public sealed class AltoraBlockWindow : TextBox {
    const int WM_SETTEXT=0xC, WM_GETTEXTLENGTH=0xE;
    [DllImport("user32.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    static extern IntPtr SendMessageW(IntPtr hwnd, int msg, IntPtr wParam, [In] char[] text);

    protected override void WndProc(ref Message m) {
        // No context menu, copy, cut or paste (including Ctrl+Insert).
        if (m.Msg==0x7B || m.Msg==0x300 || m.Msg==0x301 || m.Msg==0x302) return;
        base.WndProc(ref m);
    }

    public static void Display(MemoryMappedViewAccessor map, long offset, uint number) {
        int size=map.ReadInt32(offset+4);
        if (size<1 || size>65536 || map.ReadUInt32(offset)!=number)
            throw new InvalidOperationException();
        using (var form=new Form())
        using (var box=new AltoraBlockWindow())
        using (var font=new System.Drawing.Font("Consolas",11)) {
            form.Text="AltoraDB | local PL/SQL | stmt="+number;
            form.Width=900;
            form.Height=600;
            form.StartPosition=FormStartPosition.CenterScreen;
            box.Dock=DockStyle.Fill;
            box.Font=font;
            box.Multiline=true;
            box.ReadOnly=true;
            box.WordWrap=false;
            box.ScrollBars=ScrollBars.Both;
            box.ShortcutsEnabled=false;
            box.MaxLength=131072;
            form.Controls.Add(box);

            byte[] raw=new byte[size];
            char[] chars=new char[2*size+1];
            try {
                if (map.ReadArray(offset+8,raw,0,size)!=size || Array.IndexOf(raw,(byte)0)>=0)
                    throw new InvalidOperationException();
                int n=new UTF8Encoding(false,true).GetChars(raw,0,size,chars,0);
                // The Win32 multiline EDIT control needs CRLF for line breaks.
                int end=chars.Length-1;
                for (int i=n-1; i>=0; i--) {
                    chars[--end]=chars[i];
                    if (chars[i]=='\n' && (i==0 || chars[i-1]!='\r')) chars[--end]='\r';
                }
                Array.Copy(chars,end,chars,0,chars.Length-end);
                if (SendMessageW(box.Handle,WM_SETTEXT,IntPtr.Zero,chars)==IntPtr.Zero ||
                    SendMessageW(box.Handle,WM_GETTEXTLENGTH,IntPtr.Zero,null).ToInt32()!=chars.Length-end-1)
                    throw new InvalidOperationException();
            } catch (DecoderFallbackException) {
                // Never forward exception messages containing undecodable bytes.
                throw new InvalidOperationException();
            } finally {
                Array.Clear(raw,0,raw.Length);
                Array.Clear(chars,0,chars.Length);
            }
            form.FormClosing += delegate { SendMessageW(box.Handle,WM_SETTEXT,IntPtr.Zero,new char[1]); };
            form.ShowDialog();
        }
    }
}
'@
    }
    [AltoraBlockWindow]::Display($memory,$offset,$number)
}
function Show-BlockView($view,[int]$pidNumber) {
    # The caller has waited for the original test process to exit.
    $memory=$view.Memory
    $count=$memory.ReadInt32(8)
    if ($memory.ReadInt32(0) -ne 0x414C5431 -or $pidNumber -le 0 -or
        $memory.ReadInt32(4) -ne $pidNumber -or $count -lt 0 -or $count -gt 250) {
        throw 'Invalid local block map'
    }
    if (!$count) {Write-Host 'No PL/SQL syntax failures captured locally.'; return}
    $slots=@{}
    for ($i=0; $i -lt $count; $i++) {
        $offset=16+$i*(8+65536)
        $id=$memory.ReadUInt32($offset).ToString()
        $size=$memory.ReadInt32($offset+4)
        if ($id -eq '0' -or $slots.ContainsKey($id) -or $size -lt 1 -or $size -gt 65536) {
            throw 'Invalid local block record'
        }
        $slots[$id]=$offset
    }
    if ($memory.ReadInt32(12)) {Write-Host 'Only the first 250 failures were kept.'}
    Write-Host ('Local PL/SQL stmt numbers: '+(($slots.Keys | Sort-Object {[uint32]$_}) -join ' '))
    while ($true) {
        $answer=Read-Host 'Enter one or two stmt numbers separated by a space, or Enter to skip'
        if (!$answer) {return}
        if ($answer -cmatch '^([1-9][0-9]{0,9})(?: +([1-9][0-9]{0,9}))?\z') {
            $first=$Matches[1]
            $second=$Matches[2]
            if ($slots.ContainsKey($first) -and
                (!$second -or ($first -ne $second -and $slots.ContainsKey($second)))) {break}
        }
        Write-Host 'Choose distinct numbers from the list.'
    }
    Open-BlockWindow $memory $slots[$first] $first
    if ($second) {Open-BlockWindow $memory $slots[$second] $second}
}
