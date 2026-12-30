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
using System.Collections.Generic;
using System.IO.MemoryMappedFiles;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;

// Embedded alongside the viewer. Keep source spans in its temporary char[]
// and emit only fixed tokens and block-local ordinals, never substrings.
internal sealed class AltoraBlockShape {
    readonly char[] text;
    readonly int end;
    int pos;
    readonly List<ArraySegment<char>> names=new List<ArraySegment<char>>();
    readonly List<ArraySegment<char>> binds=new List<ArraySegment<char>>();
    static readonly string[] keywords=(
        "BEGIN DECLARE END IF THEN ELSIF ELSE CASE WHEN LOOP WHILE FOR IN OUT EXIT CONTINUE "+
        "AND OR NOT IS LIKE BETWEEN RETURN RAISE EXCEPTION OTHERS PROCEDURE FUNCTION AS "+
        "SELECT INTO FROM WHERE EXECUTE IMMEDIATE USING OPEN CLOSE FETCH "+
        "NUMBER INTEGER PLS_INTEGER BINARY_INTEGER VARCHAR VARCHAR2 CHAR BOOLEAN DATE CONSTANT").Split(' ');
    static readonly string[] methods={"ENABLE","DISABLE","GET_LINE","GET_LINES"};

    AltoraBlockShape(char[] text,int end) {
        this.text=text;
        this.end=end;
    }

    internal static string Describe(char[] text,int end) {
        try {
            var scan=new AltoraBlockShape(text,end);
            var tokens=new List<string>();
            while (scan.More()) {
                if (tokens.Count>=512) return "UNKNOWN";
                string token=scan.Next(tokens.Count==0 ? "" : tokens[tokens.Count-1]);
                if (tokens.Count==0 && token!="BEGIN" && token!="DECLARE") return "UNKNOWN";
                tokens.Add(token);
            }
            return tokens.Count==0 ? "UNKNOWN" : string.Join(" ",tokens);
        } catch (Exception) {
            // Even malformed input must not interrupt the local viewer.
            return "UNKNOWN";
        }
    }

    char Peek(int ahead=0) { return pos+ahead<end ? text[pos+ahead] : '\0'; }
    static char Fold(char c) { return c>='a' && c<='z' ? (char)(c-32) : c; }
    static bool Digit(char c) { return c>='0' && c<='9'; }
    static bool Word(char c) { return char.IsLetterOrDigit(c) || c=='_' || c=='$' || c=='#'; }

    bool More() {
        while (pos<end) {
            if (char.IsWhiteSpace(Peek())) ++pos;
            else if (Peek()=='-' && Peek(1)=='-') {
                pos+=2;
                while (pos<end && Peek()!='\r' && Peek()!='\n') ++pos;
            } else if (Peek()=='/' && Peek(1)=='*') {
                pos+=2;
                while (pos<end && !(Peek()=='*' && Peek(1)=='/')) ++pos;
                if (pos==end) throw new FormatException();
                pos+=2;
            } else return true;
        }
        return false;
    }

    bool Take(string word) {
        if (pos+word.Length>end || Word(Peek(word.Length))) return false;
        for (int i=0;i<word.Length;++i) if (Fold(Peek(i))!=word[i]) return false;
        pos+=word.Length;
        return true;
    }

    bool Dot() {
        if (!More() || Peek()!='.') return false;
        ++pos;
        return More();
    }

    // Only recognise standalone calls. Never pick a suffix of another schema
    // or a name in a diagnostic message, a quoted identifier or a bind.
    string OutputCall() {
        bool sys=Take("SYS");
        if ((sys && !Dot()) || !Take("DBMS_OUTPUT") || !Dot()) return null;
        foreach (string method in methods) {
            if (!Take(method)) continue;
            if (!More() || (Peek()!='(' && Peek()!=';')) return null;
            return (sys ? "SYS.DBMS_OUTPUT." : "DBMS_OUTPUT.")+method;
        }
        return null;
    }

    void Quoted(bool alternative) {
        char close=text[pos++];
        if (alternative) {
            if (pos==end || char.IsWhiteSpace(Peek()) || char.IsSurrogate(Peek()))
                throw new FormatException();
            close=text[pos++];
            int pair="[{(<".IndexOf(close);
            if (pair>=0) close="]})>"[pair];
        }
        while (pos<end) {
            if (text[pos++]!=close) continue;
            if (alternative) {
                if (Peek()=='\'') { ++pos; return; }
            } else if (Peek()==close) ++pos;
            else return;
        }
        throw new FormatException();
    }

    string Name(List<ArraySegment<char>> seen,string label) {
        int start=pos;
        bool quoted=Peek()=='"';
        if (quoted) Quoted(false);
        else while (Word(Peek())) ++pos;
        if (start==pos) throw new FormatException();
        int index=0;
        foreach (var span in seen) {
            if (span.Count==pos-start) {
                int i=0;
                for (;i<span.Count;++i) {
                    char a=text[start+i],b=text[span.Offset+i];
                    if (quoted ? a!=b : Fold(a)!=Fold(b)) break;
                }
                if (i==span.Count) break;
            }
            ++index;
        }
        if (index==seen.Count) seen.Add(new ArraySegment<char>(text,start,pos-start));
        return label+(index+1).ToString(System.Globalization.CultureInfo.InvariantCulture);
    }

    string Number() {
        while (Digit(Peek())) ++pos;
        if (Peek()=='.' && Peek(1)!='.') {
            ++pos;
            while (Digit(Peek())) ++pos;
        }
        if (Fold(Peek())=='E') {
            ++pos;
            if (Peek()=='+' || Peek()=='-') ++pos;
            if (!Digit(Peek())) throw new FormatException();
            while (Digit(Peek())) ++pos;
        }
        if (Fold(Peek())=='F' || Fold(Peek())=='D') ++pos;
        if (Word(Peek())) throw new FormatException();
        return "LIT_NUM";
    }

    string Next(string previous) {
        int start=pos;
        char c=Peek();
        if (Digit(c) || (c=='.' && Digit(Peek(1)))) return Number();
        if (c=='\'' || Word(c)) {
            bool alternative=Take("Q") || Take("NQ");
            if (!alternative) Take("N");
            if (Peek()=='\'') {
                Quoted(alternative);
                return "LIT_STR";
            }
            pos=start;
            if (previous=="BEGIN" || previous=="THEN" || previous=="ELSE" ||
                previous=="LOOP" || previous=="SEMI") {
                string call=OutputCall();
                if (call!=null) return call;
                pos=start;
            }
            if (Take("TRUE") || Take("FALSE")) return "LIT_BOOL";
            if (Take("NULL")) return "LIT_NULL";
            foreach (string keyword in keywords) if (Take(keyword)) return keyword;
            return Name(names,"ID");
        }
        if (c=='"') return Name(names,"ID");
        ++pos;
        switch (c) {
            case ':': if (Peek()=='=') { ++pos; return "ASSIGN"; }
                      return Name(binds,"B");
            case '=': if (Peek()=='>') { ++pos; return "NAMED"; } return "EQ";
            case '<': if (Peek()=='=') { ++pos; return "LE"; }
                      if (Peek()=='>') { ++pos; return "NE"; } return "LT";
            case '>': if (Peek()=='=') { ++pos; return "GE"; } return "GT";
            case '!': if (Peek()=='=') { ++pos; return "NE"; } break;
            case '|': if (Peek()=='|') { ++pos; return "CONCAT"; } break;
            case '.': if (Peek()=='.') { ++pos; return "RANGE"; } return "DOT";
            case '(': return "LP";
            case ')': return "RP";
            case ',': return "COMMA";
            case ';': return "SEMI";
            case '+': return "PLUS";
            case '-': return "MINUS";
            case '*': return "MUL";
            case '/': return "DIV";
            case '%': return "PERCENT";
        }
        throw new FormatException();
    }
}

internal static class AltoraBlockReader {
    internal static string Read(MemoryMappedViewAccessor map,long offset,uint number,Action<char[],int> display) {
        int size=map.ReadInt32(offset+4);
        if (size<1 || size>65536 || map.ReadUInt32(offset)!=number)
            throw new InvalidOperationException();
        byte[] raw=new byte[size];
        char[] chars=new char[2*size+1];
        try {
            if (map.ReadArray(offset+8,raw,0,size)!=size || Array.IndexOf(raw,(byte)0)>=0)
                throw new InvalidOperationException();
            int n=new UTF8Encoding(false,true).GetChars(raw,0,size,chars,0);
            string shape=AltoraBlockShape.Describe(chars,n);
            // The Win32 multiline EDIT control needs CRLF for line breaks.
            int end=chars.Length-1;
            for (int i=n-1; i>=0; i--) {
                chars[--end]=chars[i];
                if (chars[i]=='\n' && (i==0 || chars[i-1]!='\r')) chars[--end]='\r';
            }
            Array.Copy(chars,end,chars,0,chars.Length-end);
            display(chars,chars.Length-end-1);
            return shape;
        } catch (DecoderFallbackException) {
            // Never forward exception messages containing undecodable bytes.
            throw new InvalidOperationException();
        } finally {
            Array.Clear(raw,0,raw.Length);
            Array.Clear(chars,0,chars.Length);
        }
    }
}

public sealed class AltoraBlockWindow : TextBox {
    const int WM_SETTEXT=0xC, WM_GETTEXTLENGTH=0xE;
    [DllImport("user32.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    static extern IntPtr SendMessageW(IntPtr hwnd, int msg, IntPtr wParam, [In] char[] text);

    protected override void WndProc(ref Message m) {
        // No context menu, copy, cut or paste (including Ctrl+Insert).
        if (m.Msg==0x7B || m.Msg==0x300 || m.Msg==0x301 || m.Msg==0x302) return;
        base.WndProc(ref m);
    }

    public static string Display(MemoryMappedViewAccessor map, long offset, uint number) {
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

            string shape=AltoraBlockReader.Read(map,offset,number,delegate(char[] chars,int length) {
                if (SendMessageW(box.Handle,WM_SETTEXT,IntPtr.Zero,chars)==IntPtr.Zero ||
                    SendMessageW(box.Handle,WM_GETTEXTLENGTH,IntPtr.Zero,null).ToInt32()!=length)
                    throw new InvalidOperationException();
            });
            form.FormClosing += delegate { SendMessageW(box.Handle,WM_SETTEXT,IntPtr.Zero,new char[1]); };
            form.ShowDialog();
            return shape;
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
    Write-Host 'Only the anonymous structure of selected blocks will be added to the report.'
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
    foreach ($id in $first,$second) {
        if ($id) {
            $shape=Open-BlockWindow $memory $slots[$id] $id
            Note "IDE structure | stmt=$id $shape"
        }
    }
}
