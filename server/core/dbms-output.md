## SYS.DBMS_OUTPUT в сессии

Через `Session::dbms_output()` доступен буфер сообщений текущей сессии. Он сохраняется между операторами, включая неудачные попытки подготовки. Закрытие сессии освобождает буфер. Другие сессии того же экземпляра начинают с пустым буфером и выключенным выводом.

```rust
use altora_core::{Database, Instance};

let instance = Instance::new(Database::new()?)?;
let mut session = instance.open_session()?;
let output = session.dbms_output();
output.enable();
output.put("Всего ")?;
output.put_line("42")?;
output.new_line()?;
assert_eq!(output.get_line(), (Some("Всего 42".into()), 0));
assert_eq!(output.get_lines(10), [""]);
assert_eq!(output.get_line(), (None, 1));
output.disable();
# Ok::<(), altora_core::Error>(())
```

### Запись и чтение

- `enable()` устанавливает лимит 20 000 байт. Для `enable_with_size(Some(n))` ядро ограничивает число диапазоном от 2 000 до 1 000 000. Действует последний вызов. Уменьшение лимита сохраняет данные, но следующая запись должна уложиться в новый размер.
- `disable()` очищает готовые строки и незавершённый текст. До включения вызовы записи игнорируются, чтение показывает пустой буфер.
- `put` дописывает текст. `put_line` дописывает текст и завершает строку. `new_line` завершает строку, даже если она пустая. Читателю видны только готовые строки. Незавершённый текст сохраняется до следующей записи.
- `get_line()` выдаёт готовые строки по очереди без завершающего маркера. У пустой строки статус 0, у пустого буфера статус 1. `get_lines(n)` выдаёт до `n` строк в том же порядке. Длина вектора даёт фактическое число строк. При нуле вектор пуст.
- Между чтениями остаток очереди доступен. Первая успешная запись после чтения удаляет все оставшиеся готовые строки. При ошибке записи данные сохраняются.

### Ограничения реализации

[Oracle Database 19c](https://docs.oracle.com/en/database/oracle/oracle-database/19/arpls/DBMS_OUTPUT.html) допускает неограниченный вывод с `ENABLE(NULL)`. В AltoraDB вызов `enable_with_size(None)` снимает числовой лимит пакета, но оставляет защитный предел 2 МиБ на сессию. В любом режиме в очереди может быть до 65 536 готовых строк, включая пустые.

Ядро считает байты UTF-8 в готовых строках и незавершённом тексте, плюс один байт на каждый маркер завершения. Это лимит данных. Память под элементы очереди, резерв контейнеров и возвращённые вызывающему коду строки учитываются отдельно. Размер из `ENABLE` не резервирует память, а `GET_LINES` выделяет место только для доступных строк в пределах запроса.

При превышении 32 767 байт текста в одной строке `Error::code()` возвращает `ORU-10028`. При переполнении буфера по байтам или числу строк возвращается `ORU-10027`. API доступен в Rust. Передача по сети и вызовы через OCI в этот интерфейс не входят.

### Синтетические блоки BEGIN

`Session::prepare_output` разбирает блок целиком, включая пропускаемые ветви. План хранит владелец вызова и освобождает через `drop`. `OutputPlan::owner()` возвращает идентификатор сессии. Попытка выполнения в другой сессии даёт `NO_STATEMENT`. Подготовка не меняет буфер. Планы, полученные через `prepare_output`, не занимают мест в реестре SQL, не закрывают курсоры и работают с тем же состоянием пакета, что и `Session::dbms_output()`. Изменения буфера не входят в транзакции таблиц.

```rust
use altora_core::{Database, Instance, OutputBind::{In, Out}, Value::{Number, Text, Null}};

let instance = Instance::new(Database::new()?)?;
let mut s = instance.open_session()?;
let setup = s.prepare_output("begin
    if :flag = 1 then sys.dbms_output.enable(buffer_size => :n);
    else dbms_output.disable; end if;
end;")?;
let write = s.prepare_output("begin dbms_output.put_line(:msg); end;")?;
let read = s.prepare_output("begin dbms_output.get_line(status => :rc, line => :msg); end;")?;
assert_eq!(read.params()[0].name, "RC");
s.execute_output(&setup, &[In(Number(1)), In(Null)])?;
s.execute_output(&write, &[In(Text("ёж".into()))])?;
assert_eq!(s.execute_output(&read, &[Out(4), Out(3)]).unwrap_err().code(), "OUT_CAPACITY");
assert_eq!(s.execute_output(&read, &[Out(4), Out(4)])?, [Number(0), Text("ёж".into())]);
assert_eq!(s.execute_output(&read, &[Out(4), Out(4)])?, [Number(1), Null]);
# Ok::<(), altora_core::Error>(())
```

Требуется форма `BEGIN действие; ... END;`. Допустимы комментарии SQL и непустые ветви `IF a = b THEN ... [ELSE ...] END IF;`. Сравнивать можно целые числа, числовые привязки и `NULL`. Поддерживаются также `<>`, `!=`, `<`, `<=`, `>`, `>=`. Сравнение с `NULL` не выбирает ветвь THEN.

| Вызов с необязательным префиксом SYS. | Аргументы |
|---|---|
| `DBMS_OUTPUT.ENABLE` | Необязательный `buffer_size` типа NUMBER IN. Без аргумента действует лимит по умолчанию, при NULL действует защитный предел |
| `DBMS_OUTPUT.DISABLE` | Нет аргументов. Для обоих вызовов без аргументов допустимы пустые скобки |
| `DBMS_OUTPUT.PUT_LINE(item)` | VARCHAR2 IN. NULL и пустая строка завершают строку без добавления текста |
| `DBMS_OUTPUT.GET_LINE(line, status)` | VARCHAR2 OUT, NUMBER OUT. Только привязки. Пустая строка даёт `Text("")` и 0, отсутствие строки даёт `Null` и 1 |

Позиционные аргументы могут предшествовать именованным (`имя => значение`). IN принимает литерал нужного типа, NULL или привязку. В `OutputPlan::params()` каждый параметр встречается один раз в порядке первого появления, включая обе ветви. Имена без двоеточия приводятся к верхнему регистру. Чтение и запись одного имени дают IN OUT, несовместимые типы дают `TYPE_MISMATCH`.

`execute_output` принимает по одному `OutputBind` на слот. При несовпадении количества или направлений возвращаются `BIND_COUNT` или `BIND_DIRECTION`. У `Out(bytes)` и `InOut(value, bytes)` ёмкость задаётся в байтах UTF-8 без терминатора для текста и в байтах целого числа для статуса (минимум 4, для входного значения вне i32 нужно 8). IN OUT должен вмещать исходное значение на случай пропуска записи. Результат содержит только OUT и IN OUT в порядке слотов. Если ветвь с записью пропущена, OUT остаётся NULL, IN OUT сохраняет входное значение.

Вместимость проверяется до извлечения строки. При `OUT_CAPACITY` и других ошибках исполнения нет частичного результата, состояние буфера сохраняется. Для составного блока ядро выполняет действия на временной копии ограниченного буфера и заменяет его только после последнего успешного действия.

Действуют ограничения в 65 536 байт текста блока без NUL, 32 разных привязки, 32 уровня IF и 1 024 действия вместе с IF и обеими ветвями (`ACTION_LIMIT`). Длина строки ограничена 32 767 байтами UTF-8. Суммарный объём текста в PUT_LINE и GET_LINE за один запуск ограничен 2 МиБ (`OUTPUT_LIMIT`). Повторные обращения к одной привязке учитываются каждый раз. Формы DECLARE, присваивания, GET_LINES и другие процедуры в этом интерфейсе не поддержаны. Примеры служат для проверки ядра и не описывают фактические запросы IDE.

### Блоки в общем реестре сессии

`Session::prepare_with_output` выбирает разбор блока по первому токену BEGIN после комментариев. Для остальных операторов действуют правила `prepare_statement`. План блока получает `StatementKind::Output` и занимает одно из 16 общих мест вместе с SELECT и DML. Ошибка подготовки сохраняет ранее созданные планы и курсоры.

```rust
use altora_core::{Database, Instance, OutputBind::Out, StatementKind, Value::{Number, Text}};

let instance = Instance::new(Database::new()?)?;
let mut s = instance.open_session()?;
let (write, _) = s.prepare_with_output("begin dbms_output.enable;
    dbms_output.put_line('ёж'); end;")?;
s.execute_output_prepared(write, &[])?;
assert!(s.release_stmt(write));

let (read, kind) = s.prepare_with_output("begin dbms_output.get_line(:line, :rc); end;")?;
assert_eq!(kind, StatementKind::Output);
assert_eq!(s.describe(read)?.params, ["LINE", "RC"]);
assert_eq!(s.output_params(read)?.unwrap().len(), 2);
assert_eq!(s.execute_output_prepared(read, &[Out(4), Out(4)])?, [Text("ёж".into()), Number(0)]);
assert_eq!(s.current_cursor(read), None);
# Ok::<(), altora_core::Error>(())
```

У блока `describe` возвращает ноль колонок и имена слотов. Метод `output_params` возвращает типы и направления в том же порядке. Блоку без параметров соответствует `Some(&[])`, обычному SQL соответствует `None`. Чужой или освобождённый идентификатор даёт `NO_STATEMENT`.

Для блока нужен `execute_output_prepared`. Он принимает привязки и возвращает значения по правилам `execute_output`. Попытка передать ему SQL даёт `NOT_OUTPUT` и сохраняет открытый курсор. Для блока `execute_prepared` возвращает `NOT_SQL`, а `execute` и `analyze` возвращают `NOT_SELECT`. Вызов `release_stmt` освобождает план, сохраняя сообщения. COMMIT и ROLLBACK также сохраняют состояние DBMS_OUTPUT.
