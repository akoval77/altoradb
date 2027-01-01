"""Build a self-contained example except for Bash, coreutils and Java 17."""
import gzip
import hashlib
import io
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
NAME = "altoradb-requests-linux-x86_64"
DRIVER = ROOT / "clients/jdbc"
SERVER = ROOT / "server/altorad"
FILES = ("README.md", "RUN.md", "USAGE.md", "Requests.java", "demo")


def jar(classes, resources=None):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as z:
        def add(name, data):
            z.writestr(zipfile.ZipInfo(name), data, compress_type=zipfile.ZIP_DEFLATED)
        for p in sorted(classes.rglob("*.class")):
            add(p.relative_to(classes).as_posix(), p.read_bytes())
        if resources:
            service = "META-INF/services/java.sql.Driver"
            add(service, (resources / service).read_bytes())
    return output.getvalue()


def build(work):
    src = DRIVER / "src/main"
    (work / "empty").mkdir()
    javac = [os.environ.get("JAVAC", "javac"), "--release", "17", "-encoding", "UTF-8",
             "-Xlint:all", "-Werror", "-proc:none", "-classpath", str(work / "empty")]
    main = work / "main"
    example = work / "app"
    subprocess.run([*javac, "-d", main, *sorted((src / "java/org/altoradb/jdbc").glob("*.java"))],
                   check=True)
    subprocess.run([*javac, "-d", example, HERE / "Requests.java"], check=True)
    target = "x86_64-unknown-linux-gnu"
    env = os.environ.copy()
    paths = [ROOT, Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve(), Path.home()]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(
        f"--remap-path-prefix={path}=/src" for path in reversed(paths))
    subprocess.run(["cargo", "build", "--locked", "--release", "--target", target,
                    "--target-dir", work / "target"], cwd=SERVER, env=env, check=True)
    files = {name: (HERE / name).read_bytes() for name in FILES}
    files["altorad"] = (work / "target" / target / "release/altorad").read_bytes()
    files["altoradb-jdbc.jar"] = jar(main, src / "resources")
    files["requests.jar"] = jar(example)
    return files


def pack(files, path):
    with path.open("wb") as stream, gzip.GzipFile(
            fileobj=stream, mode="wb", filename="", mtime=0) as gz, tarfile.open(
            mode="w", fileobj=gz, format=tarfile.USTAR_FORMAT) as tar:
        for name, data in sorted(files.items()):
            item = tarfile.TarInfo(f"{NAME}/{name}")
            item.mode = 0o755 if name in ("demo", "altorad") else 0o644
            item.size = len(data)
            tar.addfile(item, io.BytesIO(data))


def main():
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise SystemExit("Expected Linux x86-64")
    dist = ROOT / "dist"
    dist.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dist) as tmp:
        work = Path(tmp)
        path = work / (NAME + ".tar.gz")
        pack(build(work), path)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums = work / (path.name + ".sha256")
        sums.write_text(f"{digest}  {path.name}\n", encoding="ascii")
        for f in (path, sums):
            f.replace(dist / f.name)
    print(f"Built dist/{path.name} and SHA-256")


if __name__ == "__main__":
    main()
