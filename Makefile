TARGET := i686-pc-windows-gnu
OUT := target/$(TARGET)/release
DLL := $(OUT)/altora_oci_probe.dll
EXE := $(OUT)/smoke-x86.exe
ZIP := altoradb-oci-p0-0.1.0-windows-x86.zip

.PHONY: check windows package

windows:
	cargo build --release --locked --target $(TARGET)
	i686-w64-mingw32-gcc -std=c11 -O2 -Wall -Wextra -Werror -s -o $(EXE) tests/smoke.c

check: windows
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	xvfb-run -a python3 tests/windows.py $(OUT)

package: check
	mkdir -p dist
	rm -f dist/$(ZIP)
	zip -j dist/$(ZIP) $(DLL) $(EXE) docs/oci/P0.md
	cd dist && unzip -t $(ZIP) && sha256sum $(ZIP) > $(ZIP).sha256

.PHONY: check-baseline-stages
check-baseline-stages:
	pwsh -NoProfile -File tools/oci-diagnostics/test-stage-counts.ps1
	python3 -B tools/oci-diagnostics/build.py
	xvfb-run -a pwsh -NoProfile -File tools/oci-diagnostics/exercise.ps1 -BaselineStages -Release "$(CURDIR)/dist/altoradb-oci-p1-0.16.0-windows-x86"

.PHONY: check-oci
check-oci:
	pwsh -NoProfile -File tools/oci-diagnostics/test-local-blocks.ps1
	pwsh -NoProfile -File tools/oci-diagnostics/test-profiles.ps1
	python3 -B tools/oci-diagnostics/build.py
	pwsh -NoProfile -File tools/oci-diagnostics/test-isolation.ps1
	xvfb-run -a python3 -B tools/oci-diagnostics/test.py
	xvfb-run -a pwsh -NoProfile -File tools/oci-diagnostics/exercise.ps1 -Release "$(CURDIR)/dist/altoradb-oci-p1-0.16.0-windows-x86"

.PHONY: check-oci-exact
check-oci-exact:
	xvfb-run -a python3 -B tools/oci-diagnostics/test-exact.py

.PHONY: check-sql
check-sql: check-oci-exact
	python3 -B tools/oci-diagnostics/test-break-deadline.py
	cargo build --locked --release --manifest-path server/altorad/Cargo.toml
	python3 -B tools/oci-diagnostics/build.py
	xvfb-run -a python3 -B tools/oci-diagnostics/test-sql.py
	xvfb-run -a python3 -B tools/oci-diagnostics/test-break.py
	xvfb-run -a python3 -B tools/oci-diagnostics/test-client.py

.PHONY: check-oci-jdbc
check-oci-jdbc:
	cargo build --locked --release --manifest-path server/altorad/Cargo.toml
	python3 -B tools/oci-diagnostics/build.py
	$(MAKE) -C clients/jdbc all
	xvfb-run -a python3 -B tools/oci-diagnostics/test-ledger.py

.PHONY: check-alt6
check-alt6:
	@set -e; for dir in server/core server/altorad; do \
		(cd $$dir && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && \
		 cargo test --locked && cargo test --locked --release); \
	done
	cargo test --locked --manifest-path server/core/Cargo.toml --features journal-test --test journal
	cargo test --locked --features journal-test --manifest-path server/core/Cargo.toml --test checkpoint --test metadata_recovery
	$(MAKE) check
	$(MAKE) check-oci
	$(MAKE) check-sql
	python3 -B tools/oci-diagnostics/package.py

.PHONY: check-break-timing
check-break-timing:
	python3 -B tools/oci-diagnostics/test-break-deadline.py
	python3 -B tools/oci-diagnostics/build.py
	xvfb-run -a python3 -B tools/oci-diagnostics/test-break.py --client-timing
	xvfb-run -a python3 -B tools/oci-diagnostics/test-break.py --client-timing --protocol 7

.PHONY: requests-demo
requests-demo:
	python3 -B examples/requests/package.py

.PHONY: check-requests-demo
check-requests-demo: requests-demo
	python3 -B examples/requests/test_archive_errors.py
	python3 -B examples/requests/test_archive.py dist/altoradb-requests-linux-x86_64.tar.gz
