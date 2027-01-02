#!/usr/bin/env bash
# Linux only. Use an already built, local altorad and an isolated temporary DB.
set -euo pipefail
if [[ $# != 1 || ! -f "$1" || ! -x "$1" ]]; then
    echo 'Usage: bash tools/oci-diagnostics/test-package-stock.sh /path/to/altorad' >&2
    exit 2
fi

JAVAC=${JAVAC:-javac}
JAVA=${JAVA:-java}
server=$(realpath -- "$1")
tools=$(cd "$(dirname "$0")" && pwd)
jdbc="$tools/../../clients/jdbc/src"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

make -s -C "$tools" -f package-linux.mk package-linux OUT="$work/package-linux"
make -s -C "$tools" -f package-linux.mk package-call-linux OUT="$work/package-call-linux"
make -s -C "$tools" -f package-linux.mk package-dictionary-linux OUT="$work/package-dictionary-linux"
make -s -C "$tools" -f package-linux.mk package-bind-linux OUT="$work/package-bind-linux"
make -s -C "$tools" -f package-linux.mk package-define-linux OUT="$work/package-define-linux"
make -s -C "$tools" -f package-linux.mk package-define-loss-linux OUT="$work/package-define-loss-linux"
mkdir "$work/classes"
"$JAVAC" --release 17 -encoding UTF-8 -Xlint:all -Werror -d "$work/classes" \
    "$jdbc"/main/java/org/altoradb/jdbc/*.java \
    "$jdbc"/test/java/org/altoradb/jdbc/*.java \
    "$tools/PortablePackageTest.java"
"$JAVA" -ea -cp "$work/classes:$jdbc/main/resources" org.altoradb.jdbc.PortablePackageTest \
    --scalar "$server" "$work/package-define-linux"
"$JAVA" -ea -cp "$work/classes:$jdbc/main/resources" org.altoradb.jdbc.PortablePackageTest \
    --function "$server" "$work/package-define-linux"
"$JAVA" -ea -cp "$work/classes:$jdbc/main/resources" org.altoradb.jdbc.PortablePackageTest \
    "$server" "$work/package-linux" "$work/package-call-linux" "$work/package-dictionary-linux" \
    "$work/package-bind-linux" "$work/package-define-linux" "$work/db" "$work/api-db" "$work/sessions-db" \
    "$work/package-define-loss-linux"
