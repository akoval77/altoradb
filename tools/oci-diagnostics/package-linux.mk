# Standalone Linux C11 client. Use an explicit output path outside the sources.
CC = gcc
CFLAGS = -O2
COMMON = -std=c11 -pedantic -Wall -Wextra -Werror
WIRE = package-loopback.c package-wire.c block-wire.c dictionary-wire.c
SOURCES = package-linux.c $(WIRE) package-statement.c sql-shape.c
API_SOURCES = package-api.c package-api-linux.c $(WIRE) package-statement.c sql-shape.c \
              block-bind.c dictionary-define.c dictionary-select.c

.PHONY: package-linux package-call-linux package-dictionary-linux package-bind-linux package-define-linux package-api check-api check
package-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-linux'; exit 1; }
	$(CC) $(COMMON) $(CFLAGS) $(SOURCES) -o "$(OUT)"

package-call-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-call-linux'; exit 1; }
	$(CC) $(COMMON) $(CFLAGS) package-call-linux.c $(WIRE) -o "$(OUT)"

package-dictionary-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-dictionary-linux'; exit 1; }
	$(CC) $(COMMON) $(CFLAGS) package-dictionary-linux.c $(WIRE) -o "$(OUT)"

package-bind-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-bind-linux'; exit 1; }
	$(CC) $(COMMON) $(CFLAGS) package-bind-linux.c block-bind.c $(WIRE) -o "$(OUT)"

package-define-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-define-linux'; exit 1; }
	@set -eu; out=$$(mktemp -d); trap 'rm -rf -- "$$out"' EXIT; \
	$(MAKE) -f package-linux.mk package-api OUT="$$out/libpackage-api.a"; \
	cp package-api.h package-define-linux.c "$$out/"; \
	$(CC) $(COMMON) $(CFLAGS) "$$out/package-define-linux.c" "$$out/libpackage-api.a" -o "$(OUT)"

# Keep the observer out of both the library and the ordinary client.
LOSS_FLAGS = -DPACKAGE_LOSS_TEST package-loss-test.c -Wl,--wrap=recv,--wrap=send,--wrap=connect
.PHONY: package-define-loss-linux
package-define-loss-linux:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/package-define-loss-linux'; exit 1; }
	@set -eu; out=$$(mktemp -d); trap 'rm -rf -- "$$out"' EXIT; \
	$(MAKE) -f package-linux.mk package-api OUT="$$out/libpackage-api.a"; \
	$(CC) $(COMMON) $(CFLAGS) $(LOSS_FLAGS) package-define-linux.c "$$out/libpackage-api.a" -o "$(OUT)"

# Build a fresh archive in a private directory, never update an old archive
# in place (it might still contain objects no longer present in API_SOURCES).
package-api:
	@test -n "$(OUT)" || { echo 'Specify OUT=/path/to/libpackage-api.a'; exit 1; }
	@set -eu; out=$$(mktemp -d); trap 'rm -rf -- "$$out"' EXIT; \
	for src in $(API_SOURCES); do \
	    $(CC) $(COMMON) $(CFLAGS) -c "$$src" -o "$$out/$${src%.c}.o"; \
	done; \
	$(AR) rcs "$$out/libpackage-api.a" "$$out"/*.o; \
	mv "$$out/libpackage-api.a" "$(OUT)"

check-api:
	@set -eu; out=$$(mktemp -d); trap 'rm -rf -- "$$out"' EXIT; \
	$(MAKE) -f package-linux.mk package-api OUT="$$out/libpackage-api.a"; \
	$(CC) $(COMMON) $(CFLAGS) package-api-test.c "$$out/libpackage-api.a" -o "$$out/test"; \
	"$$out/test"; \
	cp package-api.h package-api-client-test.c "$$out/"; \
	$(CC) $(COMMON) $(CFLAGS) "$$out/package-api-client-test.c" "$$out/libpackage-api.a" -o "$$out/client"; \
	$(CC) $(COMMON) $(CFLAGS) $(LOSS_FLAGS) package-define-linux.c "$$out/libpackage-api.a" -o "$$out/loss"; \
	python3 -B test-package-api.py "$$out/client" "$$out/loss"; \
	$(CC) $(COMMON) $(CFLAGS) "$$out/package-api-client-test.c" "$$out/libpackage-api.a" \
	    package-short-io-test.c -Wl,--wrap=send,--wrap=recv -o "$$out/short"; \
	python3 -B test-package-api.py "$$out/short"

check: check-api
	@set -eu; out=$$(mktemp -d); trap 'rm -f "$$out/test"; rmdir "$$out"' EXIT; \
	run_test() { $(CC) $(COMMON) $(CFLAGS) "$$@" -o "$$out/test"; "$$out/test"; }; \
	$(MAKE) -f package-linux.mk package-call-linux OUT="$$out/test"; \
	run_test package-wire.c package-wire-test.c; \
	run_test package-wire.c block-wire.c block-wire-test.c; \
	run_test package-wire.c block-wire.c block-bind.c block-bind-test.c; \
	run_test package-wire.c block-wire.c block-bind.c block-bind-input-test.c; \
	run_test package-wire.c block-wire.c block-bind.c block-bind-output-test.c; \
	run_test package-wire.c block-wire.c block-execute-test.c; \
	run_test package-wire.c dictionary-wire.c dictionary-wire-test.c; \
	run_test package-wire.c block-wire.c block-bind.c dictionary-wire.c dictionary-define.c dictionary-define-test.c; \
	run_test sql-shape.c sql-shape-test.c; \
	run_test package-wire.c sql-shape.c package-statement.c package-statement-test.c; \
	$(MAKE) -f package-linux.mk package-linux OUT="$$out/test"; \
	python3 -B test-package-loopback.py "$$out/test"; \
	$(CC) $(COMMON) $(CFLAGS) $(SOURCES) package-short-io-test.c -Wl,--wrap=send,--wrap=recv -o "$$out/test"; \
	python3 -B test-package-loopback.py "$$out/test" --short-io; \
	$(CC) $(COMMON) $(CFLAGS) $(WIRE) block-loopback-test.c -o "$$out/test"; \
	python3 -B test-block-loopback.py "$$out/test"; \
	$(CC) $(COMMON) $(CFLAGS) $(WIRE) block-loopback-test.c package-short-io-test.c -Wl,--wrap=send,--wrap=recv -o "$$out/test"; \
	python3 -B test-block-loopback.py "$$out/test" --short-io; \
	$(CC) $(COMMON) $(CFLAGS) $(WIRE) block-bind.c dictionary-define.c dictionary-loopback-test.c -o "$$out/test"; \
	python3 -B test-dictionary-loopback.py "$$out/test"; \
	$(CC) $(COMMON) $(CFLAGS) $(WIRE) block-bind.c dictionary-define.c dictionary-loopback-test.c package-short-io-test.c -Wl,--wrap=send,--wrap=recv -o "$$out/test"; \
	python3 -B test-dictionary-loopback.py "$$out/test" --short-io; \
	$(MAKE) -f package-linux.mk package-dictionary-linux OUT="$$out/test"; \
	python3 -B test-package-dictionary.py "$$out/test"; \
	$(MAKE) -f package-linux.mk package-bind-linux OUT="$$out/test"; \
	python3 -B test-package-bind.py "$$out/test"; \
	$(MAKE) -f package-linux.mk package-define-linux OUT="$$out/test"
