# Проверка H и G v12 на Linux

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

Ожидаются `PASS package H v12` и `PASS package G v12`.

Транспорт отправляет H без номера запроса, снимает статус ответа и передаёт кодеку 31 байт. При отказе согласования кодек вызывает `close` без повторного запроса. После успеха владелец очищает данные управления вызовом `package_forget`.

После согласования передай в `package_ddl` текст SQL в UTF-8 без NUL (от 1 до 65 536 байт) и ожидаемую часть пакета (`PACKAGE_SPECIFICATION` или `PACKAGE_BODY`). В запросе G идёт только текст SQL. Транспорт добавляет номер запроса и проверяет его эхо.

- При `PACKAGE_OK` пакет опубликован. Если `result.invalid == 1`, проверь `code`, `line` и `column`. Нумерация начинается с единицы. Для ALTER координаты относятся к сохранённому CREATE.
- При `PACKAGE_INPUT` отправки нет. При `PACKAGE_REJECTED` команда отклонена, код отказа хранится в контексте транспорта. В обоих случаях канал остаётся открыт.
- При `PACKAGE_PROTOCOL` или `PACKAGE_TRANSPORT` результат неизвестен. Кодек закрывает канал без повторной отправки.

Каждый вызов очищает предыдущую диагностику в `PackageResult`.
