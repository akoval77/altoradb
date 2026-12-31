# Ядро AltoraDB

Библиотека `altora_core` выполняет запросы к [пользовательским таблицам](select-tables.md), [представлениям словаря](dictionary.md), `DUAL` и `V$VERSION` с колонками `NUMBER` и `VARCHAR2`. Для автономной проверки нужны Rust, rustfmt и Clippy. Проверено с Rust 1.88 на Linux. Из корня репозитория выполни команды ниже.

```sh
cd server/core
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --release
cargo test --locked --features journal-test --test journal --test checkpoint --test metadata_recovery --test package_recovery
```

Временная база `Database::new()` работает в памяти. В [дисковой базе v2](storage.md) ядро синхронизирует [журнал](journal.md) до публикации строк и определений таблиц. Для хранения пакетов создайте базу через `Database::create_with_packages(path)` с WAL v3. `Instance::checkpoint()` вручную сохраняет [контрольную точку](storage.md#контрольная-точка-v1-v2-и-v3) на Unix. `Database::open` проверяет журнал целиком и применяет группы после снимка. Если снимка нет, восстановление начинается с первой группы. Перед открытием сохраните отдельную копию для диагностики — неполный хвост будет удалён. Дисковый режим экспериментальный, используйте синтетические базы.

В `tests/queries.rs` проверяются порции 2, 2, 1, повторный запуск, раннее закрытие, обратный порядок ветвей, дубли и сравнение привязок с литералами до 201 ключа. В `tests/limits.rs` проверяются границы размеров и арифметики. В `tests/text.rs` проверяются смешанные результаты, UTF-8, кавычки, типы ветвей, сортировка и ограничения на строки. В `tests/catalog.rs` проверяются служебные запросы, метаданные и отказы для неподдерживаемых форм. Проверки клиента OCI и SQL Window выполняются отдельно.

## Типизированный результат

```rust
use altora_core::{prepare, ColumnType, Value};

let stmt = prepare("select :n as id, 'O''Brien' as name from dual
                    union all select 2, 'Ёжик № 7 — Москва' from dual
                    union all select 3, '' from dual order by 1").unwrap();
assert_eq!(stmt.columns(), ["ID", "NAME"]);
assert_eq!(stmt.column_types(), [
    ColumnType::Number, ColumnType::Varchar2("Ёжик № 7 — Москва".len())
]);

let mut cursor = stmt.execute_typed(&[1]).unwrap();
assert_eq!(cursor.fetch(2).unwrap(), [
    [Value::Number(1), Value::Text("O'Brien".into())],
    [Value::Number(2), Value::Text("Ёжик № 7 — Москва".into())],
]);
assert_eq!(cursor.fetch(2).unwrap(), [[Value::Number(3), Value::Null]]);
```

## Числовой результат

Для запросов только с числовыми колонками доступен прежний `execute()`. Если среди колонок есть `VARCHAR2`, этот метод возвращает `TYPE_MISMATCH` до выполнения.

```rust
use altora_core::prepare;

let stmt = prepare("select 2 as k, :v * 3 as amount from dual
                    union all select 1, 10 + :V from dual order by 1").unwrap();
assert_eq!(stmt.columns(), ["K", "AMOUNT"]);
assert_eq!(stmt.params(), ["V"]);

let mut cursor = stmt.execute(&[7]).unwrap();
assert_eq!(cursor.fetch(1).unwrap(), [[1, 17]]);
assert_eq!(cursor.fetch(1).unwrap(), [[2, 21]]);
assert!(cursor.fetch(1).unwrap().is_empty());

let mut next = stmt.execute(&[-3]).unwrap();
assert_eq!(next.fetch(2).unwrap(), [[1, 7], [2, -9]]);
```

## Встроенный каталог и локальный профиль

Оба источника из `src/catalog.rs` содержат по одной строке. Для каждого допустим префикс `SYS.`. Ядро проверяет имена колонок в каждой ветви при подготовке запроса.

| Запрос | Колонка | Тип | Значение |
|---|---|---|---|
| `SELECT BANNER FROM V$VERSION` | `BANNER` | `VARCHAR2(24)` | `AltoraDB Database 0.15.0` |
| `SELECT * FROM V$VERSION` | `BANNER` | `VARCHAR2(24)` | `AltoraDB Database 0.15.0` |
| `SELECT USER FROM DUAL` | `USER` | `VARCHAR2(6)` | `ALTORA` |
| `SELECT USER FROM SYS.DUAL` | `USER` | `VARCHAR2(6)` | `ALTORA` |

В таблице приведены результаты для `open_session()` и автономного `altora_core::prepare`. В сессии `USER` возвращает имя её пользователя. Ширина `VARCHAR2` равна длине имени в байтах. Для `UNION ALL` ядро берёт максимальную ширину колонки по всем ветвям. Выражение доступно с обоими источниками и не входит в `*`. Например, `SELECT BANNER AS product, USER login, 1 AS n FROM V$VERSION` возвращает одну запись с двумя текстовыми колонками и числом. Для `DUAL` поля не определены, поэтому `SELECT * FROM DUAL` и `SELECT BANNER FROM DUAL` отклоняются. Список с `*` должен состоять только из звёздочки.

### Служебные запросы IDE

В одном запуске с версией 0.11.0 [сводка IDE SQL](../../tools/oci-diagnostics/SQL-SHAPE.md) показала следующие отказы. Числа обозначают вызовы `OCIStmtPrepare`, включая повторные подготовки.

| Признаки и результат | До готовности | После готовности |
|---|---:|---:|
| `SELECT V_VERSION NONE SYNTAX` | 148 | 188 |
| `SELECT DUAL USER UNKNOWN_NAME` | 2 | 1 |
| `PLSQL NONE USER SYNTAX` | 139 | 108 |

`PLSQL NONE USER` означает начало с `BEGIN` или `DECLARE`, отсутствие распознанного источника и признак `USER`. Возможны совпадения с локальными именами. По этим признакам нельзя установить текст блока, направление привязок или ожидаемый результат. Например, присваивание `BEGIN :result := USER; END;` — лишь синтетический тест отказа. Методы `prepare` и `prepare_statement` отклоняют блоки PL/SQL, вызовы `SYS_CONTEXT` и запросы с фильтрами по встроенным источникам. Для синтетических блоков с `DBMS_OUTPUT` есть [отдельный интерфейс сессии](dbms-output.md). Чтобы оценить эффект поддержки `SELECT`, нужен повторный запуск IDE.

## Автономный SQL для встроенных источников

- Источник `SELECT` — `DUAL` или `V$VERSION` с необязательным префиксом `SYS.`. Ветви одинаковой ширины можно объединять через `UNION ALL`. В конце допустимы `ORDER BY` по одной позиции от единицы с необязательным `ASC` или `DESC` и завершающая точка с запятой.
- Для проверки соединения можно выполнить `SELECT 1 FROM SYS.DUAL`. Запрос `SELECT COUNT(*) AS n FROM DUAL` возвращает число строк источника в колонке `N`. В `DUAL` одна строка. Каждая ветвь `UNION ALL` считает строки отдельно. В ветви с `COUNT(*)` это единственная колонка. Другие аргументы `COUNT`, арифметика над агрегатом, фильтрация и группировка не поддерживаются.
- Между токенами и на границах запроса допустимы комментарии `--` до конца строки и `/* ... */` без вложения. Имена параметров внутри них игнорируются.
- Целые десятичные литералы и именованные параметры `:name`. Подстановку `&name` выполняет клиент перед подготовкой. Скобки и унарные знаки имеют приоритет перед умножением и делением, далее идут сложение и вычитание. Операции одного приоритета выполняются слева направо. Все значения, включая промежуточные результаты, должны помещаться в `i64`. Деление требует целого результата.
- Строковый литерал в одинарных кавычках задаёт отдельную колонку. Регистр, пробелы, переносы строк, маркеры комментариев и двоеточия внутри строки сохраняются. Два апострофа подряд задают один апостроф. После замены таких пар длина ограничена 4 000 байтами UTF-8. Превышение даёт ошибку `STRING_LENGTH`. Пустая строка `''` возвращает `Value::Null`.
- В каждой позиции `UNION ALL` нужен один и тот же тип во всех ветвях. Числовые выражения и `COUNT(*)` дают `ColumnType::Number`. Для строк `ColumnType::Varchar2(n)` задаёт максимальную длину в байтах UTF-8 среди ветвей, минимум 1 даже для пустой строки. Смешение чисел и строк в одной позиции даёт `TYPE_MISMATCH` при подготовке запроса.
- Псевдонимы с `AS` или без него. Имена колонок берутся из первой ветви. Без псевдонима `BANNER` и `USER` сохраняют свои имена. Другим выражениям ядро присваивает `EXPR_1`, `EXPR_2` и так далее. Имена параметров и псевдонимы соответствуют `[A-Za-z][A-Za-z0-9_]{0,29}`. Регистр игнорируется. Метаданные возвращаются в верхнем регистре.
- Ограничения на запрос составляют 65 536 байт UTF-8 без NUL, включая комментарии, 1 024 ветви, 32 колонки, 32 разных параметра и 32 уровня вложения скобок и унарных операций. В автономном `prepare` строковые параметры, арифметика со строками, отдельный литерал `NULL`, таблицы пользователя и PL/SQL не поддерживаются.

## Выполнение автономного запроса

1. `prepare` в `src/parser.rs` выделяет токены, проверяет структуру и согласует типы колонок и записывает числовые выражения в обратной польской записи. Повторные ссылки на параметр получают один индекс. `params()` возвращает имена без двоеточия в порядке первого упоминания.
2. `execute_typed` и `execute` в `src/lib.rs` принимают значения `i64` в этом порядке. Каждая ветвь вычисляет одну строку. Все строки помещаются в память. Без сортировки сохраняется порядок ветвей, с сортировкой сохраняется порядок строк с равными ключами. Дубликаты остаются в результате. Строки сравниваются побайтово в UTF-8. При сортировке по возрастанию `NULL` идёт последним, по убыванию — первым.
3. Каждый запуск создаёт собственный курсор `TypedCursor` или `Cursor` соответственно. Владелец может закрыть старый курсор через `drop`. Вызов `fetch` принимает от 1 до 1 024 строк и передаёт очередную порцию вызывающему коду. После конца результата все допустимые вызовы возвращают пустую порцию.

`Error::code()` возвращает фиксированный код без SQL и значений. Например, `BIND_COUNT` означает несовпадение числа привязок, `NUMERIC_OVERFLOW` — выход за диапазон, `DIVISION_BY_ZERO` — нулевой делитель, `FRACTIONAL_RESULT` — дробный результат. После ошибки вычисления подготовленный оператор можно выполнить повторно. Ошибка `FETCH_LIMIT` сохраняет текущую позицию курсора.

## Сессии в памяти

`Database` передаётся экземпляру `Instance` по значению. Каждый вызов `open_session` создаёт независимую сессию с общей ссылкой на экземпляр. Удаление сессии освобождает все её операторы и курсоры. База живёт до освобождения последней ссылки на экземпляр.

```rust
use altora_core::{Database, Instance, Value};

let instance = Instance::new(Database::new()?)?;
let mut a = instance.open_session()?;
let mut b = instance.open_session()?;
let sql = "select :n as k from dual union all select 20 from dual";
let sa = a.prepare(sql)?;
let sb = b.prepare(sql)?;
assert_eq!(b.describe(sb)?.columns, ["K"]);
let ca = a.execute(sa, &[17])?;
let cb = b.execute(sb, &[7])?;
assert_eq!(b.fetch(ca, 1).unwrap_err().code(), "NO_CURSOR");
assert_eq!(a.fetch(ca, 1)?, [[Value::Number(17)]]);
drop(a);
assert_eq!(b.fetch(cb, 2)?, [[Value::Number(7)], [Value::Number(20)]]);
assert!(b.close_cursor(cb));
assert!(b.release_stmt(sb));
# Ok::<(), altora_core::Error>(())
```

### Пользователь и текущая схема

Локальный сервер TCP открывает все соединения через `open_session()` от имени ALTORA. Протокол не принимает личность клиента. Для синтетических проверок доверенный код ядра может создать пользователей и открыть сессии от их имени. Ядро проверяет владельца схемы при CREATE, DROP и [изменении прав](tables.md#владелец-схемы-и-права-на-таблицу). Для чтения, DML и получения метаданных действуют отдельные права на конкретную таблицу. Аутентификации нет. Создание пользователей и схем, GRANT и REVOKE доступны во временной базе и на диске с WAL v2 или v3. В старом WAL v1 эти операции дают `UNSUPPORTED_JOURNAL_METADATA`.

```rust
use altora_core::{Database, Instance};

let db = Instance::new(Database::new()?)?;
let id = db.create_principal("alpha")?;
let schema = db.create_schema("reports", "alpha")?;
let mut a = db.open_session_as("alpha")?;
let b = db.open_session_as("ALPHA")?;
a.set_current_schema("reports")?;
assert_eq!(a.principal_id(), id);
assert_eq!(a.schema_id(), schema);
assert_eq!(a.user(), "ALPHA");
assert_eq!(b.current_schema(), "ALPHA");
# Ok::<(), altora_core::Error>(())
```

`create_principal` одновременно создаёт одноимённую начальную схему. Для ALTORA уже созданы ALTORA и APP. Имя SYS зарезервировано. Прямой API принимает одно имя по правилам [имён таблиц](tables.md) без пробелов и комментариев. Неизвестный пользователь даёт `NO_PRINCIPAL`, выбор отсутствующей схемы даёт `NO_SCHEMA`. Ошибка оставляет прежнюю схему.

Вызов `set_current_schema` меняет поиск коротких имён только для следующих обращений этой сессии. Он сохраняет `USER`, транзакцию, точки сохранения и курсоры. При подготовке плана ядро закрепляет найденное определение таблицы. Последующая смена схемы не перенаправляет такой план на другую таблицу.

### Планы и курсоры сессии

Метод `Session::prepare` заменяет все прежние планы и курсоры, даже если разбор завершился ошибкой. Вызов `Session::prepare_additional` сохраняет прежние планы. В одном реестре сессии доступно до 16 планов SELECT, DML и [блоков DBMS_OUTPUT](dbms-output.md) суммарно (`STATEMENT_LIMIT`). Каждый SELECT может открыть один курсор. Общий лимит результатов открытых курсоров составляет 2 МиБ на сессию (`RESULT_LIMIT`). В расчёт входят массивы строк, ячеек и байты строковых значений на момент открытия. Резерв снимается при закрытии курсора. Временная память выполнения, планы и полные версии строк за пределами проекции учитываются отдельно от этого предела.

Повторное выполнение своего оператора закрывает прежний курсор. После ошибки выполнения план можно запустить снова. Ошибка размера порции сохраняет позицию, допустимы значения от 1 до 1024. После конца данных `fetch` продолжает возвращать пустую порцию. Автономный `prepare` по-прежнему позволяет открыть несколько курсоров одного плана.

[Дисковая база](storage.md) сохраняет `DatabaseId` между открытиями. `Database::new()` создаёт временную базу со своим ID. Каждый вызов `Instance::new` выдаёт новый `InstanceId`. Идентификаторы сессий, операторов и курсоров действуют только в текущем процессе. При исчерпании их номеров создание нового объекта завершается ошибкой `ID_EXHAUSTED`. Обращение с чужим или устаревшим ID возвращает `NO_STATEMENT` или `NO_CURSOR`. При закрытии такой ID даёт `false` и не затрагивает текущий объект.

Тесты в `tests/identity.rs`, `tests/sessions.rs` и `tests/prepared.rs` проверяют публичный API. Модульные тесты проверяют время жизни экземпляра и независимые обходы снимка на тестовом каталоге. Для пользовательских таблиц доступны [CREATE TABLE, DROP TABLE, INSERT, UPDATE, DELETE, поиск по ключу и снимки строк](tables.md). Для чтения используй [табличный SELECT](select-tables.md). [TCP-сервер](../altorad/) использует API сессии во всех версиях протокола. В версиях 3–5 он передаёт клиенту числовые ID через `number()`. Методы `statement_id` и `cursor_id` сопоставляют номера только с действующими объектами данной сессии.


### Отдельная выдача SELECT

Сразу после подготовки `Session::describe` возвращает `descriptors` в порядке `columns`. Автономный план предоставляет тот же срез через `Statement::descriptors()`. Дескрипторы принадлежат плану и сохраняются при пустом результате, NULL, повторном запуске и ошибке. Для UNION ALL ширина учитывает все ветви. У прежних выражений допуск NULL равен `Nullability::Unknown`. Методы `precision()`, `scale()` и `size()` возвращают для целого NUMBER значения 19, 0 и 8, для VARCHAR2 — 0, 0 и максимальное число байтов UTF-8. У DML и блоков список дескрипторов пуст.

```rust
use altora_core::{Database, Instance, ResultType, ResultValue, Value};

let mut s = Instance::new(Database::new()?)?.open_session()?;
let (id, _) = s.prepare_with_output("select cast(:p as varchar2(8)) as x from dual")?;
assert_eq!(s.describe(id)?.descriptors[0].data_type, ResultType::Varchar2(8));
let cursor = s.execute_result(id, &[Value::Null])?;
assert_eq!(s.fetch_result(cursor, 1)?, [[ResultValue::Null]]);
# Ok::<(), altora_core::Error>(())
```

`execute_result` и `execute_result_with` принимают только подготовленный SELECT и обычные привязки `Value`. Курсор читается через `fetch_result`. Попытка смешать его с `fetch` или вызвать `fetch_result` для обычного курсора даёт `TYPE_MISMATCH` без сдвига. Встроенные источники резервируют в тех же 2 МиБ ёмкости массивов строк, ячеек `ResultValue` и текста. Таблицы, JOIN и словарь сохраняют расчёт по проекции и преобразуют только выдаваемую порцию. До выдачи ядро сверяет число имён, типов, дескрипторов и ячеек. Нарушение формы даёт `INVALID_PLAN`.

Эти методы относятся к API ядра. TCP v1–v6 продолжает использовать прежние ширины и `fetch`. В [TCP v7](../altorad/README.md#протокол-версии-7) сервер выбирает способ исполнения по `statement_kind` и проверяет предел выдачи по `describe_cursor_result` до чтения курсора. Типы таблиц и параметров, каталог и журнал остаются прежними.

### Точный NUMBER в DUAL

В API ядра `prepare_v7` разрешает `CAST(литерал AS NUMBER(p,s))` отдельным столбцом одного SELECT из DUAL или SYS.DUAL. Допустимы NULL и десятичные литералы со знаком или без него. Цифры обязательны перед точкой и после неё. Пробелы и комментарии внутри числа запрещены. Вместе с точными константами можно выбирать обычные выражения и привязки. Для описания используется `describe_result`, для чтения — пара `execute_result` и `fetch_result`. Арифметика с точными значениями, фильтры, сортировка и UNION не входят в этот режим.

```rust
use altora_core::{Database, Instance, ResultValue};
let mut s = Instance::new(Database::new()?)?.open_session()?;
let (id, _) = s.prepare_v7("select cast(-12.305 as number(5,2)) as n from dual")?;
let n = s.describe_result(id)?.descriptors[0];
assert_eq!((n.precision(), n.scale(), n.size()), (5, 2, 16));
let cursor = s.execute_result(id, &[])?;
assert_eq!(s.fetch_result(cursor, 1)?, [[ResultValue::Decimal(-1231)]]);
# Ok::<(), altora_core::Error>(())
```

Точность p лежит в диапазоне 1…38, масштаб s в диапазоне 0…p. Нарушения дают `DECIMAL_PRECISION` или `DECIMAL_SCALE`. Коэффициент хранится как i128 в единицах 10⁻ˢ. При подготовке округление половины идёт от нуля. Если после округления требуется больше p цифр, подготовка возвращает `NUMERIC_OVERFLOW`. У типизированного NULL сохраняются p и s. Даже при p = 19 и s = 0 тип результата остаётся `Decimal` в отличие от обычного целого выражения.

### Календарная DATE в DUAL

В том же режиме `prepare_v7` поддерживает `TO_DATE('2000-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')` и `CAST(NULL AS DATE)`. Их можно выбирать рядом с точными числами и обычными полями. Маска регистрозависимая. Другая форма даёт `SYNTAX`. Значение требует ровно 19 символов ASCII с указанными разделителями. Неверное значение даёт `INVALID_DATE` при подготовке. Годы от 0001 до 9999, григорианские правила на всём диапазоне, время от 00:00:00 до 23:59:59 без часового пояса. У дескриптора DATE размер 7, точность и масштаб равны нулю. Значение `ResultValue::Date` хранит шесть полей, `Date::new` и `Date::parse` проверяют их при создании.

### Подготовленные операторы

Вызов `Session::prepare_statement` добавляет один SELECT, INSERT, UPDATE или DELETE в тот же реестр, что и `prepare_additional`. Метод `Session::prepare_with_output` дополнительно принимает блоки BEGIN с вызовами DBMS_OUTPUT. Прежние планы и результаты сохраняются даже при ошибке подготовки. Для CREATE и DROP используй `execute_ddl`. Метод `describe` для DML возвращает пустые списки столбцов и типов, а имена параметров перечисляет по первому появлению в операторе.

```rust
use altora_core::{Database, Instance, Outcome, StatementKind, Value::*};

let mut s = Instance::new(Database::new()?)?.open_session()?;
s.execute_ddl("create table t (id number primary key, label varchar2(8))")?;
let (insert, kind) = s.prepare_statement("insert into t values (:id, :label)")?;
assert_eq!(kind, StatementKind::Insert);
assert_eq!(s.describe(insert)?.params, ["ID", "LABEL"]);
let (query, _) = s.prepare_statement("select label from t where id=:id")?;
assert_eq!(s.execute_prepared(insert, &[Number(1), Null])?, Outcome::Affected(1));
let Outcome::Cursor(c) = s.execute_prepared(query, &[Number(1)])? else { unreachable!() };
assert_eq!(s.fetch(c, 1)?, [[Null]]);
# Ok::<(), altora_core::Error>(())
```

`execute_prepared` принимает срез `Value`. Обычный параметр SELECT остаётся числовым, в том числе в WHERE. Строка или NULL вместо числа даёт `TYPE_MISMATCH`. Для сравнения с VARCHAR2 в SELECT доступен строковый литерал. Привязки DML поддерживают числа, текст и NULL по правилам таблицы. Успешный INSERT возвращает `Outcome::Affected(1)`, UPDATE и DELETE возвращают число подходящих строк, включая ноль. DML не создаёт курсора. Методы `execute` и `analyze` отклоняют ID оператора записи с `NOT_SELECT`.

Для текстового параметра в проекции DUAL используйте `prepare_with_output` и явную ширину в байтах UTF-8. Например, следующий код подготавливает запрос один раз и передаёт NULL и строку по очереди.

```rust
use altora_core::{Database, Instance, Outcome, Value};
let instance = Instance::new(Database::new()?)?;
let mut session = instance.open_session()?;
let (plan, _) = session.prepare_with_output("select cast(:p as varchar2(16)) as v from dual")?;
for value in [Value::Null, Value::Text("ёж".into())] {
    let Outcome::Cursor(c) = session.execute_prepared(plan, std::slice::from_ref(&value))? else {
        panic!("expected a cursor");
    };
    assert_eq!(session.fetch(c, 1)?, [[value]]);
}
# Ok::<(), altora_core::Error>(())
```

Допустимы ширины 1–4000. Метаданные известны уже при подготовке. Пустая строка даёт NULL, встроенный NUL отклоняется с `BAD_ENCODING`. При превышении ширины возвращается `STRING_LENGTH` без усечения. Имя без учёта регистра занимает одну позицию. При нескольких CAST одного параметра значение должно помещаться в каждый из них. Совмещение строкового и числового контекста для одного имени даёт `TYPE_MISMATCH` при подготовке. Поддержана только эта форма CAST в DUAL, включая ветви UNION ALL. Преобразование чисел в строки, текстовые параметры в фильтрах и CAST внутри SELECT INTO пока недоступны.

Планы таблиц сохраняют ID и версию определения. При выполнении ядро сверяет их с каталогом и проверяет права сессии под той же блокировкой, под которой получает снимок SELECT или применяет DML. После ожидания строки или ключа ядро повторяет эти проверки до нового отбора строк. DROP и повторный CREATE делают прежние планы непригодными для выполнения (`STALE_TABLE`). Открытый курсор другого плана дочитывает результат по закреплённым версиям строк.

## Отмена одного запуска

Методы `Session::execute_with`, `execute_prepared_with` и `execute_output_prepared_with` принимают `&Execution` последним аргументом. Обычные вызовы используют пустую проверку. Сессия, план и курсор не сохраняют контекст. В `Execution::new` передают две функции. Первая читает флаг отмены, вторая проверяет разрыв соединения. Под блокировкой каталога вызывается только первая функция. В ней нельзя ждать, обращаться к базе или выполнять ввод-вывод.

При закреплении версий, отборе строк и подготовке массовых изменений ядро проверяет сигнал через каждые 256 строк. Для `ORDER BY` ядро стабильно сортирует порции и проверяет сигнал также при слиянии. Отмена до установки курсора освобождает временные ссылки и оставляет доступным весь резерв результата. Повторный запуск уже закрыл прежний курсор плана. Курсоры других планов остаются открыты.

При `CANCELLED` ядро отбрасывает подготовленные изменения оператора. Более ранние изменения и точки сохранения остаются в транзакции. После последней проверки и начала применения ядро возвращает фактический результат. Сценарии для DML, SELECT и DBMS_OUTPUT собраны в [тестах отмены](tests/cancellation.rs).

## Транзакции сессии

По умолчанию успешный DML фиксируется автоматически (Auto, в том числе TCP v4). Вызов `enable_transactions()` включает ручную фиксацию до конца сессии (Manual, TCP v5 и v6). Повторный вызов сохраняет работу. В обоих режимах чтение получает снимок на начало оператора.

Изменения разных строк одной таблицы могут идти в независимых транзакциях. При конфликте строки или первичного ключа DML ждёт и повторно проверяет условие на актуальных данных. В прямом API выполняй конкурирующие операции в разных потоках, чтобы владелец мог завершить транзакцию. Метод `execute_prepared_with` позволяет прервать ожидание через `Execution`.

```rust
use altora_core::{Database, Instance};

let db = Instance::new(Database::new()?)?;
let mut a = db.open_session()?;
let b = db.open_session()?;
a.enable_transactions();
a.execute_ddl("create table t (id number primary key)")?;
let t = b.table("t")?;
a.execute_insert("insert into t values (1)", &[])?;
a.savepoint("keep")?;
a.execute_insert("insert into t values (2)", &[])?;
a.execute_tx("rollback to keep")?;
assert_eq!(a.row_snapshot(&t)?.scan().len(), 1);
assert_eq!(b.row_snapshot(&t)?.scan().len(), 0);
a.commit()?;
assert_eq!(b.row_snapshot(&t)?.scan().len(), 1);
# Ok::<(), altora_core::Error>(())
```

Команды `commit`, `rollback`, `savepoint`, `rollback_to` и их SQL-формы через `execute_tx` доступны в Manual. В Auto они возвращают `TX_DISABLED`. После успешного разбора CREATE или DROP ядро фиксирует предшествующую транзакцию до проверки каталога. Данные и точки сохранения остаются в памяти процесса. [Правила видимости, отката и публикации](transactions.md) проверяются в `tests/transactions.rs`.
