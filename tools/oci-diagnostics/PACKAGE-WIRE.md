# Проверка H v12 на Linux

Из корня репозитория запусти отдельный тест C11. Ответы синтетические, сокеты и сервер не нужны.

```sh
(
    set -eu
    out=$(mktemp -d)
    trap 'rm -f "$out/package-wire-test" && rmdir "$out"' EXIT
    cd tools/oci-diagnostics
    gcc -std=c11 -O2 -Wall -Wextra -Werror -pedantic package-wire.c package-wire-test.c -o "$out/package-wire-test"
    "$out/package-wire-test"
)
```

Ожидается `PASS package H v12`. Транспорт отправляет H без номера запроса, снимает статус ответа и передаёт кодеку 31 байт. При отказе согласования кодек вызывает `close` без повторного запроса. После успеха владелец очищает данные управления вызовом `package_forget`.
