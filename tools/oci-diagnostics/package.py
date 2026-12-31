"""Package only verified OCI runtime files, never profiles or logs."""
from hashlib import sha256
from pathlib import Path
import shutil
from zipfile import ZIP_DEFLATED, ZipFile
from build import OUT, SRC


def package():
    manifest = OUT / 'SHA256SUMS'
    if sha256(manifest.read_bytes()).hexdigest() not in (OUT/'Diagnose.ps1').read_text():
        raise ValueError('Stale manifest')
    shutil.copyfile(SRC/'README.md', OUT/'README.md')
    launcher=(OUT/'Test-AltoraIsolation.ps1').read_text()
    for name in ('altora_oci_probe.dll','diag-check.exe','sql-check.exe','sql-text.exe','sql-v7.exe','altorad.exe'):
        if sha256((OUT/name).read_bytes()).hexdigest() not in launcher:
            raise ValueError('Stale launcher')
    entries = ['README.md', 'Diagnose.ps1', 'Test-AltoraIsolation.ps1', manifest.name]
    for sample in ('SQL.md', 'SQL-SHAPE.md', 'ALT-6-service.sql', 'ALT-6-window.sql',
                   'ALT-6-window-201.sql', 'ALT-7-window.sql', 'ALT-7-exact.sql'):
        shutil.copyfile(SRC/sample, OUT/sample)
        entries.append(sample)
    for line in manifest.read_text().splitlines():
        expected, name = line.split()
        if name != Path(name).name or name in entries or sha256((OUT/name).read_bytes()).hexdigest() != expected:
            raise ValueError(name)
        if name.endswith(('.dll', '.exe')):
            data = (OUT/name).read_bytes()
            root = str(SRC.parents[1])
            if any(root.encode(enc) in data for enc in ('utf-8', 'utf-16le')):
                raise ValueError(f'Absolute build directory in {name}')
        entries.append(name)
    archive = OUT.parent / (OUT.name + '.zip')
    with ZipFile(archive, 'w', ZIP_DEFLATED) as z:
        for name in entries:
            z.write(OUT/name, OUT.name+'/'+name)
    with ZipFile(archive) as z:
        if z.testzip() is not None:
            raise ValueError('Archive validation failed')
    archive.with_suffix('.zip.sha256').write_text(f'{sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n')
    print(len(entries), 'verified files in', archive)


if __name__ == '__main__':
    package()
