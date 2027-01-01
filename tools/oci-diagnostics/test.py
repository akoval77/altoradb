"""Check the single Win32 adapter and its host-side self-test in isolation."""
from pathlib import Path
import os
import re
import shutil
import subprocess
import tempfile
from build import SRC, OUT, CC, FLAGS

# Observed Windows calls from docs/oci/traces/0.5.0.txt, independent of the DLL.
REGRESSION = """CALL OCIEnvCreate mode=3 custom=0 wide=0 extra=0 rc=0
CALL OCIHandleAlloc type=3 extra=0 rc=0
CALL OCIHandleAlloc type=8 extra=0 rc=0
CALL OCIHandleAlloc type=2 extra=0 rc=0
CALL OCIHandleAlloc type=2 extra=0 rc=0
CALL OCIHandleAlloc type=9 extra=0 rc=0
CALL OCIServerAttach mode=0 rc=-1
CALL OCIErrorGet type=2 record=1 bytes=0 rc=-1
CALL OCIErrorGet type=2 record=1 bytes=4001 rc=0
CALL OCIHandleFree type=8 rc=0
CALL OCIHandleFree type=3 rc=0
CALL OCIHandleFree type=2 rc=0
CALL OCIHandleFree type=2 rc=0
CALL OCIHandleFree type=9 rc=0
CALL OCIHandleFree type=1 rc=0""".splitlines()

SESSION_CYCLE = REGRESSION[:6] + [
    'CALL OCIServerAttach mode=0 rc=0',
    'CALL OCIAttrSet type=3 attr=6 rc=0',
    'CALL OCIAttrGet type=3 attr=6 rc=0',
    'CALL OCIAttrSet type=9 attr=22 rc=0',
    'CALL OCIAttrSet type=9 attr=23 rc=0',
    'CALL OCISessionBegin mode=0 rc=-1',
    'CALL OCIErrorGet type=2 record=1 bytes=4001 code=2 rc=0',
    'CALL OCIServerDetach mode=0 rc=0',
] + REGRESSION[9:]


def read_log(path):
    raw=path.read_bytes()
    for marker in ('PRIVATE_FIXTURE','QA_USER_SENTINEL','QA_PASS_SENTINEL','127.0.0.1','ALTORA_P0'):
        for encoding in ('ascii','utf-16le'):
            assert marker.encode(encoding) not in raw,'test input leaked into OCI log'
    return raw.decode('ascii').splitlines()


def run():
    api = [n for line in (SRC/'functions.txt').read_text().splitlines()
           for n in line.split('#')[0].split()]
    assert len(api) == 228
    pe = subprocess.check_output(['i686-w64-mingw32-objdump','-p',OUT/'altora_oci_probe.dll'],text=True)
    assert 'file format pei-i386' in pe
    assert set(re.findall(r'DLL Name: (\S+)',pe.lower(),re.I)) == {'kernel32.dll','msvcrt.dll','ws2_32.dll'}
    assert set(re.findall(r'^\s*\[\s*\d+\] (\w+)$',pe,re.M)) == set(api)
    assert 'Forwarder RVA' not in pe
    with tempfile.TemporaryDirectory(prefix='Altora test ') as tmp:
        work=Path(tmp)
        for name in ('altora_oci_probe.dll','functions.txt','diag-check.exe'):
            shutil.copyfile(OUT/name,work/name)
        tempw=subprocess.check_output(['winepath','-w',work],text=True).strip()
        dll=tempw+'\\altora_oci_probe.dll'
        env=dict(os.environ,ALTORA_OCI_PROBE_DIR=tempw)
        env.pop('ALTORA_OCI_LOCAL_ATTACH',None)
        env.pop('ALTORA_OCI_LOCAL_SESSION',None)
        env.pop('ALTORA_OCI_TEST_PORT',None)
        env.pop('ALTORA_OCI_PROTOCOL',None)
        env.pop('ALTORA_OCI_EXTENSIONS',None)
        ref=[row.split() for row in (SRC/'oracle11g.txt').read_text().splitlines()]
        assert len(ref)==173
        (work/'requests.txt').write_text(''.join(name+'\n' for _,name in ref))
        def wine(exe,*args,local=False,session=False):
            child=dict(env,ALTORA_OCI_LOCAL_ATTACH='1') if local else env
            if session: child=dict(child,ALTORA_OCI_LOCAL_SESSION="1")
            return subprocess.run(['wine',work/exe,dll,*args],cwd=work,env=child,text=True,
                                  stdout=subprocess.PIPE,timeout=90,check=True).stdout.splitlines()
        for case in ('load','query','call','all','replay','login','regression','session','lifecycle'):
            result=wine('diag-check.exe',case,local=case in ('session','lifecycle'),session=case=='lifecycle')
            if case=='replay':
                assert result[:-1]==['REPLAY '+s+' '+n+(' 0' if s=='FOUND' else ' 127') for s,n in ref]
            pid=result[-1].split()[3]
            path=work/f'p0-{pid}.log'
            lines=read_log(path)
            path.unlink()
            assert lines[0]=='ATTACH main' and lines[-1]=='DETACH main',lines
            calls=lines[1:-1]
            if case=='regression':
                assert calls==REGRESSION,calls
            elif case=='session':
                assert calls==SESSION_CYCLE*2,calls
            elif case=='lifecycle':
                assert calls[:6]==REGRESSION[:6] and calls[-6:]==REGRESSION[-6:]
                assert calls.count('CALL OCISessionBegin mode=0 rc=0')==2
                for fn,kind in [('OCIServerVersion',3),('OCIServerRelease',8)]:
                    assert sum(row.startswith(f'CALL {fn} type={kind} bytes=') and row.endswith(' rc=0')
                               for row in calls)==2
                assert calls.count('CALL OCISessionEnd mode=0 rc=0')==2
                assert calls.count('CALL OCIServerDetach mode=0 rc=0')==2
                assert calls.count('CALL OCIAttrGet type=3 attr=7 rc=-1')==2
            elif case=='login':
                names=[line.split()[1] for line in calls]
                assert names==(['OCIEnvCreate']+['OCIHandleAlloc']*5+['OCIServerAttach']+['OCIErrorGet']*2)*3+['OCIHandleFree']*18
                assert [line.split('rc=')[-1] for line in calls]==(['0']*6+['-1','0','100'])*3+['0']*18
            else:
                assert calls==(['CALL OCIHandleAlloc type=0 extra=0 rc=-2'] if case=='call' else []),calls
            print('PASS',case,result[-1],len(calls),'calls',flush=True)
        subprocess.run([CC,*FLAGS,'-municode',str(SRC/'lifecycle-boundary.c'),
                        '-o',str(work/'lifecycle-boundary.exe')],check=True)
        print(*wine('lifecycle-boundary.exe'))
        lifecycle_log,=work.glob('p0-*.log')
        assert read_log(lifecycle_log)[-1]=='DETACH main'
        lifecycle_log.unlink()
        subprocess.run([CC,*FLAGS,'-municode',str(SRC/'boundary.c'),'-o',str(work/'boundary.exe')],check=True)
        print(*wine('boundary.exe'))
        boundary_log,=work.glob('p0-*.log')
        lines=read_log(boundary_log)
        assert lines[0]=='ATTACH main' and lines[-1]=='DETACH main'
if __name__=='__main__':
    run()
