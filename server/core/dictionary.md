# Представления словаря

Шесть представлений показывают пользовательские таблицы и их столбцы. Встроенные источники, сам словарь, сведения о сессиях, блокировках и планах в выдачу не входят.

## Порядок и типы полей

Первое поле во всех представлениях содержит имя схемы. В `USER_*` оно называется `SCHEMA_NAME`, в `ALL_*` — `OWNER`. Например, таблица `APP.T` принадлежит пользователю `ALTORA`, а оба поля содержат `APP`. Расширение AltoraDB `SCHEMA_NAME` позволяет различать одноимённые таблицы одного пользователя в разных схемах.

| Представление | Поля в порядке SELECT * |
|---|---|
| `USER_OBJECTS` | `SCHEMA_NAME, OBJECT_NAME, OBJECT_TYPE` |
| `ALL_OBJECTS` | `OWNER, OBJECT_NAME, OBJECT_TYPE` |
| `USER_TABLES` | `SCHEMA_NAME, TABLE_NAME` |
| `ALL_TABLES` | `OWNER, TABLE_NAME` |
| `USER_TAB_COLUMNS` | `SCHEMA_NAME, TABLE_NAME, COLUMN_NAME, COLUMN_ID, DATA_TYPE, DATA_LENGTH, NULLABLE, PRIMARY_KEY` |
| `ALL_TAB_COLUMNS` | `OWNER, TABLE_NAME, COLUMN_NAME, COLUMN_ID, DATA_TYPE, DATA_LENGTH, NULLABLE, PRIMARY_KEY` |

| Поля | Тип | Значение |
|---|---|---|
| `SCHEMA_NAME`, `OWNER`, `OBJECT_NAME`, `TABLE_NAME`, `COLUMN_NAME` | `VARCHAR2(30)` | Имя из каталога в верхнем регистре |
| `OBJECT_TYPE` | `VARCHAR2(5)` | `TABLE` |
| `COLUMN_ID` | `NUMBER` | Позиция в определении таблицы, начиная с единицы |
| `DATA_TYPE` | `VARCHAR2(8)` | `NUMBER` или `VARCHAR2` |
| `DATA_LENGTH` | `NUMBER` | Объявленная ширина `VARCHAR2` в байтах UTF-8, для `NUMBER` — NULL |
| `NULLABLE` | `VARCHAR2(1)` | `Y` при допустимом NULL, иначе `N` |
| `PRIMARY_KEY` | `VARCHAR2(1)` | Расширение AltoraDB по `TableColumn.primary_key`. Для первичного ключа `Y`, иначе `N` |

`Session::describe` возвращает те же типы и ширины для пустого результата. В обычном профиле только `DATA_LENGTH` допускает NULL.

## Точные типы

В `Database::new_typed()` и [дисковой базе v3](storage.md#типизированная-база-на-диске) представления `USER_TAB_COLUMNS` и `ALL_TAB_COLUMNS`, в том числе с префиксом `SYS.`, добавляют после `PRIMARY_KEY` два поля типа `NUMBER` с допуском NULL. Оба поля доступны и в пустом каталоге. Значения определяет объявление колонки.

| Объявление | DATA_TYPE | DATA_LENGTH | DATA_PRECISION | DATA_SCALE |
|---|---|---:|---:|---:|
| `NUMBER` | NUMBER | NULL | NULL | NULL |
| `NUMBER(19,0)` | NUMBER | NULL | 19 | 0 |
| `NUMBER(5,2)` | NUMBER | NULL | 5 | 2 |
| `DATE` | DATE | NULL | NULL | NULL |
| `VARCHAR2(8)` | VARCHAR2 | 8 | NULL | NULL |

## Чтение и права

- `USER_*` охватывают все схемы, которыми владеет пользователь сессии. `ALL_*` дополнительно включают чужие таблицы с правом `Metadata`. Смена текущей схемы не меняет набор видимых объектов. Права на чтение и изменение данных независимы от права на метаданные.
- `Session::prepare`, `prepare_additional`, `prepare_statement` и `prepare_with_output` принимают короткое имя представления или префикс `SYS.`. Автономный `altora_core::prepare` и методы `prepare_builtin`, `prepare_additional_builtin` по-прежнему обслуживают только `DUAL` и `V$VERSION`.
- Для одноимённой пользовательской таблицы в SQL укажи схему явно, например `ALTORA.ALL_TABLES`. При попытке CREATE TABLE, DROP TABLE, INSERT, UPDATE или DELETE через имя представления ядро возвращает `BUILTIN_TABLE`. Действуют обычные [границы фиксации DDL](transactions.md). Прямой вызов `Session::table` ищет физическую таблицу по прежним правилам.
- Синтаксис повторяет [табличный SELECT](select-tables.md). Доступны `*` или до 32 имён, одно сравнение WHERE и один ключ ORDER BY по имени или позиции. Для чисел разрешены выражения с числовыми привязками, для строк справа нужен литерал. Составные условия, LIKE, JOIN и строковые привязки в WHERE не поддерживаются. Без ORDER BY порядок строк не определён.
- Подготовленный план хранит описание запроса. При каждом EXECUTE ядро под одной блокировкой чтения закрепляет видимые определения таблиц, затем освобождает каталог до фильтрации и сортировки. Курсор хранит результат до закрытия или следующего запуска того же плана, включая случаи отзыва прав и DROP. Действуют общие правила отмены, порции FETCH от 1 до 1024 строк и лимит результатов 2 МиБ на сессию.
- EXPLAIN и ANALYZE учитывают только видимые строки. Узел `BuiltinScan` содержит полное имя представления. При наличии WHERE оценка числа строк после фильтра равна половине числа видимых строк с округлением вверх. Принудительный выбор способа чтения таблицы возвращает `NO_TABLE_ACCESS`.

## Контрольная выборка для D1

В пустой схеме APP выполни команды по отдельности.

```sql
CREATE TABLE APP.T (ID NUMBER PRIMARY KEY, LABEL VARCHAR2(8), GRP NUMBER NOT NULL);

SELECT OWNER, TABLE_NAME, COLUMN_NAME, COLUMN_ID, DATA_TYPE, DATA_LENGTH, NULLABLE
FROM ALL_TAB_COLUMNS WHERE OWNER = 'APP' ORDER BY COLUMN_ID;
```

| OWNER | TABLE_NAME | COLUMN_NAME | COLUMN_ID | DATA_TYPE | DATA_LENGTH | NULLABLE |
|---|---|---|---:|---|---:|---|
| APP | T | ID | 1 | NUMBER | NULL | N |
| APP | T | LABEL | 2 | VARCHAR2 | 8 | Y |
| APP | T | GRP | 3 | NUMBER | NULL | N |

После `DROP TABLE APP.T` выборка пуста. После повторного CREATE с `LABEL VARCHAR2(16)` длина LABEL равна 16. Для `getTables` используй `ALL_TABLES`, для `getColumns` и `getPrimaryKeys` — `ALL_TAB_COLUMNS`. Включи `PRIMARY_KEY` в проекцию для проверки ключа. В примере значения по порядку равны `Y, N, N`. Имя столбца не определяет ключ. Фильтруй дополнительные шаблоны и имена таблиц в JDBC после серверной проверки видимости. Для `getSchemas` уникальные значения `OWNER` из `ALL_TABLES` отражают только схемы с видимыми таблицами. Источника пустых схем в этих представлениях нет.

[Тест ядра](tests/dictionary.rs) сверяет все шесть выборок с `Session::table` для владельца и второго пользователя с собственной одноимённой таблицей. Для второго пользователя строки APP.T в `USER_*` отсутствуют на каждом шаге.

| Состояние APP.T | Метаданные APP.T в ALL_* второго пользователя | Чтение данных APP.T |
|---|---|---|
| После CREATE, до выдачи прав | Нет | Нет |
| Выдано Select | Нет | Да |
| Добавлено Metadata | Да | Да |
| Отозвано Metadata | Нет | Да |
| Только права INSERT, UPDATE и DELETE | Нет | Нет |
| Только Metadata | Да | Нет |
| После DROP и повторного CREATE до новой выдачи | Нет | Нет |

Два соединения TCP открываются от имени `ALTORA`. Для проверки двух пользователей тест использует `create_principal` и `open_session_as` непосредственно в ядре.

## Отдельная проверка Object Browser на Windows

В изолированной базе с OCI x86 обнови дерево объектов после CREATE, DROP и повторного CREATE из сценария D1. На каждом шаге сверь список таблиц, порядок колонок, типы, ширину LABEL и допустимость NULL с запросами к `ALL_TABLES` и `ALL_TAB_COLUMNS` в той же сессии. Если общую сессию подтвердить не удалось, отметь это как пробел проверки. Для диагностики IDE собирай только счётчики обращений к известным объектам без текста запросов, привязок и данных. Служебные отказы `SYNTAX` для запросов к `V$VERSION` не позволяют восстановить форму SQL или подтвердить работу браузера. Этот прогон выполняется отдельно от тестов ядра и D1.
