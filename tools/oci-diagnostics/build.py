"""Build a separate Win32 diagnostic, leaving the simple P0 DLL untouched."""
import hashlib
import os
import shlex
from pathlib import Path
import re
import shutil
import subprocess

SRC = Path(__file__).resolve().parent
OUT = SRC.parents[1] / 'dist' / 'altoradb-oci-p1-0.16.0-windows-x86'
CC = 'i686-w64-mingw32-gcc'
FLAGS = ['-std=c11', '-Wall', '-Wextra', '-Werror', '-Os', '-s', '-Wl,--no-insert-timestamp',
         f'-ffile-prefix-map={SRC.parents[1]}=.']


def link_probe(lib, client, *, extra_flags=()):
    tmp = SRC.parents[1] / 'target' / 'diagnostics'
    subprocess.run([CC,*FLAGS,*extra_flags,'-shared','-static-libgcc','-I',str(tmp),str(SRC/'probe.c'),str(SRC/'runtime.c'),
                    str(client),str(SRC/'sql-shape.c'),str(tmp/'probe.def'),'-lws2_32','-o',str(lib)],check=True)


def build():
    api = [x for line in (SRC/'functions.txt').read_text().splitlines()
           for x in line.split('#')[0].split()]
    if len(set(api)) != len(api) or not all(re.fullmatch(r'OCI[A-Za-z0-9]+|o[a-z]+', x) for x in api):
        raise ValueError('Invalid or duplicate export')
    if len(set(n.lower() for n in api)) != len(api):
        raise ValueError('Case collision in exports')
    baseline = [line.split() for line in (SRC/'oracle11g.txt').read_text().splitlines()]
    if (len(baseline) != 173 or len({n for _,n in baseline}) != 173
            or [(s,n) for s,n in baseline if s != 'FOUND'] != [('NULL','OCIStmtGetNextResult')]
            or any((name in api) != (status == 'FOUND') for status,name in baseline)):
        raise ValueError('Unexpected Oracle 11g lookup matrix')
    OUT.mkdir(parents=True, exist_ok=True)
    tmp = SRC.parents[1] / 'target' / 'diagnostics'
    tmp.mkdir(parents=True, exist_ok=True)
    exports = tmp / 'probe.def'
    exports.write_text('EXPORTS\n'+'\n'.join(api)+'\n')
    lib = OUT / 'altora_oci_probe.dll'
    implemented = {'OCIEnvCreate','OCIBreak','OCIEnvInit','OCIEnvNlsCreate','OCIHandleAlloc',
                   'OCIHandleFree','OCIServerAttach','OCIServerDetach','OCIAttrSet',
                   'OCIAttrGet','OCISessionBegin','OCISessionEnd','OCIErrorGet','OCIClientVersion',
                   'OCIServerVersion','OCIServerRelease','OCIDescriptorAlloc','OCIDescriptorFree',
                   'OCIStmtPrepare','OCIBindByPos','OCIBindByName','OCIStmtExecute','OCIParamGet',
                   'OCITransCommit','OCITransRollback',
                   'OCIDefineByPos','OCIStmtFetch','OCIStmtFetch2'}
    variants = {
        'PTR': ['OCIStringPtr','OCIRawPtr','OCIXmlDbInitXmlCtx'],
        'ZERO': ['OCIStringSize','OCIRawSize','OCIRefHexSize','OCICollMax'],
        'REF': ['OCIRefIsNull'], 'VOID': ['OCIRefClear'],
        'STOP': ['OCIPStreamFromXMLType','OCIPStreamRead','OCIPStreamClose',
                 'ociepgoe','ociepmsg'],
    }
    kinds = {n:k for k,names in variants.items() for n in names}
    if (not kinds.keys() <= set(api)-implemented or not implemented <= set(api)
            or len(kinds) != sum(map(len,variants.values()))):
        raise ValueError('Invalid diagnostic variant mapping')
    (tmp/'stubs.inc').write_text(''.join(
        f"STUB_{kinds.get(name, 'STATUS')}({name})\n" for name in api if name not in implemented))
    link_probe(lib, SRC/'altora_client.c')
    server = SRC.parents[1] / 'server' / 'altorad'
    target = 'i686-pc-windows-gnu'
    # Keep compiler source locations relative in distributable binaries.
    env = os.environ.copy()
    flags = (env['CARGO_ENCODED_RUSTFLAGS'].split('\x1f') if env.get('CARGO_ENCODED_RUSTFLAGS')
             else shlex.split(env.get('RUSTFLAGS', '')))
    flags.append(f'--remap-path-prefix={SRC.parents[1]}=.')
    env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join(flags)
    subprocess.run(['cargo', 'build', '--locked', '--release', '--target', target,
                    '--manifest-path', str(server/'Cargo.toml')], check=True, env=env)
    shutil.copyfile(server/'target'/target/'release'/'altorad.exe', OUT/'altorad.exe')
    bundle = [lib, OUT/'altorad.exe']
    shutil.copyfile(SRC/'oracle11g.txt',OUT/'oracle11g.txt')
    bundle.append(OUT/'oracle11g.txt')
    shutil.copyfile(SRC/'functions.txt',OUT/'functions.txt')
    print(len(api),'direct exports')
    for dest, source in [('sql-check.exe','sql-check.c'),('sql-text.exe','sql-text.c'),
                         ('sql-v7.exe','sql-v7.c'),
                         ('diag-check.exe','client.c'),('observe.exe','watcher.c'),('lookup-check.exe','lookup-check.c')]:
        subprocess.run([CC,*FLAGS,'-municode',str(SRC/source),'-o',str(OUT/dest)],check=True)
        bundle.append(OUT/dest)
    bundle.append(OUT/'functions.txt')
    # Only generated names go into the manifest. Old experimental files do not ship.
    manifest=''.join(hashlib.sha256(f.read_bytes()).hexdigest()+'  '+f.name+'\n' for f in bundle)
    (OUT/'SHA256SUMS').write_text(manifest)
    if (SRC/'Diagnose.ps1').is_file():
        stamp=hashlib.sha256(manifest.encode()).hexdigest()
        (OUT/'Diagnose.ps1').write_text((SRC/'Diagnose.ps1').read_text().replace('@MANIFEST@',stamp))
    launcher=(SRC/'Test-AltoraIsolation.ps1').read_text()
    if launcher.count('# @LOCAL_BLOCK_VIEW@')!=1:
        raise ValueError('Missing local viewer placeholder')
    launcher=launcher.replace('# @LOCAL_BLOCK_VIEW@',(SRC/'local-blocks.ps1').read_text(encoding='ascii'))
    for token,file in [('@DLL_SHA256@',lib),('@CHECK_SHA256@',OUT/'diag-check.exe'),
                       ('@SERVER_SHA256@',OUT/'altorad.exe'),('@SQL_SHA256@',OUT/'sql-check.exe'),
                       ('@SQL_TEXT_SHA256@',OUT/'sql-text.exe'),('@SQL_V7_SHA256@',OUT/'sql-v7.exe')]:
        if launcher.count(token)!=1:
            raise ValueError('Missing launcher checksum field')
        launcher=launcher.replace(token,hashlib.sha256(file.read_bytes()).hexdigest())
    # Render the DLL's numeric reason enum. Only these compile-time labels
    # may appear in the summary, never text supplied by a peer or the IDE.
    for field, header, prefix, first in [
            ('SQL_REASONS', 'altora_client.h', 'AR', 'OK'),
            ('SQL_KINDS', 'sql-shape.h', 'SK', 'NONE'),
            ('SQL_OBJECTS', 'sql-shape.h', 'SO', 'NONE'),
            ('SQL_BLOCKS', 'sql-shape.h', 'SBL', 'NONE'),
            ('SQL_ACTIONS', 'sql-shape.h', 'SA', 'NONE'),
            ('SQL_ROUTINES', 'sql-shape.h', 'SR', 'NONE'),
            ('SQL_FUNCTIONS', 'sql-shape.h', 'SF', 'NONE')]:
        token = f'@{field}@'
        entries = re.findall(rf'\b{prefix}_([A-Z_][A-Z0-9_]*)\s*=\s*(\d+)\b',
                             (SRC/header).read_text())
        if (launcher.count(token) != 1 or not entries or entries[0] != (first, '0')
                or any(int(code) != i for i, (_, code) in enumerate(entries))
                or len({name for name, _ in entries}) != len(entries)):
            raise ValueError(f'Invalid diagnostic mapping for {field}')
        launcher = launcher.replace(token, ' '.join(name for name, _ in entries))
    if launcher.count('@EXPORTS@')!=1:
        raise ValueError('Missing export list')
    (OUT/'Test-AltoraIsolation.ps1').write_text(launcher.replace('@EXPORTS@',' '.join(api)))
    return bundle


if __name__ == '__main__':
    build()
