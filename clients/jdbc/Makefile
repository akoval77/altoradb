JAVAC ?= javac
JAVA ?= java
CARGO ?= cargo
SERVER := ../../server/altorad
COMPILE = $(JAVAC) --release 17 -encoding UTF-8 -Xlint:all -Werror
RUN = $(JAVA) -ea -cp build/main:build/test

.PHONY: all check test integration compile-tests clean

all:
	rm -rf build/main
	$(COMPILE) -d build/main src/main/java/org/altoradb/jdbc/*.java

compile-tests: all
	rm -rf build/test
	$(COMPILE) -cp build/main -d build/test src/test/java/org/altoradb/jdbc/*.java

test: compile-tests
	$(RUN) org.altoradb.jdbc.PeerTest

integration: compile-tests
	$(CARGO) build --locked --manifest-path $(SERVER)/Cargo.toml --target-dir $(SERVER)/target
	$(RUN) org.altoradb.jdbc.ServerTest $(SERVER)/target/debug/altorad

check: test integration

clean:
	rm -rf build
