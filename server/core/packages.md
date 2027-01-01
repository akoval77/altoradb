## Компиляция пакетов

Передайте спецификацию и тело двумя отдельными строками. Проверку тела можно
повторить с той же спецификацией после исправления исходника.

```rust
use altora_core::{Database, Instance, PackagePart};

let instance = Instance::new(Database::new().unwrap()).unwrap();
let mut s = instance.open_session().unwrap();
s.execute_ddl("create table app.t (id number, label varchar2(16))").unwrap();
let spec = s.compile_package_specification("
    create package app.lookup_pkg as
      procedure find_label(k in number, v out varchar2(16));
    end lookup_pkg;").unwrap();
let sql = "create or replace package body app.lookup_pkg as
      calls number := 0;
      procedure find_label(k in number, v out varchar2(16)) as
        next_call number := calls + 1;
      begin
        select missing into v from app.t where id = k;
        calls := next_call;
        if calls > 0 then dbms_output.put_line(v); end if;
      end find_label;
    end lookup_pkg;";
let diagnostic = s.compile_package_body(sql, &spec).unwrap_err();
assert_eq!(diagnostic.part, PackagePart::Body);
assert_eq!(diagnostic.error.code(), "UNKNOWN_NAME");
assert_eq!((diagnostic.line, diagnostic.column), (6, 16));

let fixed = sql.replace("missing", "label");
let body = s.compile_package_body(&fixed, &spec).unwrap();
assert_eq!(body.procedures()[0].name, "FIND_LABEL");
assert_eq!(body.dependencies()[0].name, "T");
assert_eq!(body.dependencies()[0].version, s.table("app.t").unwrap().version);
```

Результат компиляции содержит проверенный код без идентификатора сессии.
Компилятор разрешает имена и типы в обеих ветвях IF, связывает столбцы
и переменные с позициями и сохраняет планы запросов. Таблица в примере
пуста. Во время проверки строки не читаются, выражения не вычисляются,
состояние пакета не создаётся. Компиляция сохраняет очередь DBMS_OUTPUT,
открытые курсоры и текущую транзакцию.

Методы `schema()`, `name()` и `replace()` описывают заголовок переданной
части. При отсутствии явной схемы используется `Session::current_schema()`
на момент разбора каждой части. `procedures()` возвращает процедуры в порядке
спецификации. Для каждой доступны имя и последовательность параметров
`OutputParam` с типом и направлением. Имена приводятся к верхнему регистру.

### Поддерживаемые определения

- Одна часть имеет форму `CREATE [OR REPLACE] PACKAGE [BODY] [схема.]имя AS ... END [имя];`.
  Имя DBMS_OUTPUT зарезервировано. Имя после END должно совпадать с начальным.
- В спецификации объявите хотя бы одну процедуру. В теле каждой процедуре
  соответствует ровно одна реализация с разделом AS и непустым блоком BEGIN.
  Имена, порядок, явные направления IN или OUT и типы параметров должны совпасть.
  Для процедуры без параметров допустимы пустые скобки и запись без скобок.
- Перед процедурами в теле можно объявить закрытые переменные с литералом
  или NULL. Без инициализатора предполагается NULL. Локальная переменная
  в разделе AS процедуры может получать значение выражения с уже объявленными
  именами. Повторы имён переменных и параметров в области видимости запрещены.
- Поддерживаются NUMBER с целочисленной арифметикой i64 и VARCHAR2(n) шириной
  от 1 до 32 767 байт UTF-8. Компилятор проверяет ширину текстового литерала
  при присваивании. Проверка фактического размера переменного значения требует исполнения.
- Разрешены присваивания, числовые условия `IF ... THEN ... [ELSE ...] END IF;`,
  `SELECT ... INTO ... FROM схема.таблица` и `[SYS.]DBMS_OUTPUT.PUT_LINE`.
  Запись в IN запрещена и для присваиваний, и для целей INTO. Внутри запроса
  совпадение используемого имени переменной с именем столбца даёт `AMBIGUOUS_NAME`.
  Привязки с двоеточием допустимы только в вызывающем блоке.
- Перегрузки, функции, IN OUT, рекурсия, другие вызовы, CHARARR, обработчики
  исключений, DDL, DML, динамический SQL и управление транзакциями в процедуре
  не поддерживаются. Прежние правила анонимных блоков сохраняются.

### Целочисленный цикл FOR

В теле процедуры пакета можно выполнить непустую последовательность действий
для каждого целого числа в диапазоне. Например, если суммируемое значение
находится в столбце qty, то цикл выглядит так.

```sql
FOR i IN REVERSE 1..p_last LOOP
  SELECT qty INTO v_qty FROM altora.stock WHERE id = i;
  IF v_qty > 0 THEN
    v_total := v_total + v_qty;
  END IF;
END LOOP;
```

Обе границы входят в диапазон. При каждом входе в цикл числовые выражения
вычисляются один раз слева направо. Две точки должны стоять рядом.
Без REVERSE счёт идёт от нижней границы к верхней, с REVERSE от верхней
к нижней. Если нижняя больше верхней, оба варианта пропускают тело.
При NULL возвращается `TYPE_MISMATCH`, при переполнении арифметики
`NUMERIC_OVERFLOW`. Диапазон не материализуется.

Индекс доступен только внутри тела и только для чтения. Имя должно быть
свободно при входе. После END LOOP это имя можно использовать снова.
Компилятор проверяет даже тело пустого диапазона. Чтобы в начале нижней
границы сослаться на переменную reverse перед знаком + или -, заключите
её в скобки, например `(reverse) + 1..n`.

Отдельно от ограничений на размер текста и число команд в исходнике
на один вызов отведено 4 096 шагов. Шаг расходуется на каждое выполненное
присваивание, включая инициализатор локальной переменной, SELECT INTO,
PUT_LINE, проверку IF и вход в FOR. Действия тела учитываются на каждой
итерации. У вложенных циклов общий счётчик. Так, без инициализаторов
один FOR с одним присваиванием может выполнить 4 095 итераций. Следующий
шаг вернёт `STEP_LIMIT`. После ошибки следующий вызов начинает счёт заново.

[Вызов из JDBC](../../clients/jdbc/README.md#сводка-в-цикле-for)
показывает возврат двух выходных параметров. В анонимных блоках циклы
не поддерживаются. WHILE, курсорные циклы и EXIT пока недоступны.

### Зависимости и границы проверки

Для SELECT INTO нужна одна пользовательская таблица с явно указанной схемой.
Разрешение имён идёт с правом Select текущего пользователя. Одного Metadata
недостаточно. `PackageBody::dependencies()` перечисляет ссылки в порядке
первого появления без повторов. Каждая ссылка содержит схему, имя и версию
определения `Table::version`. Повторная компиляция заново разрешает имена
и проверяет права.

`Session::parse_alter_package` разбирает `ALTER PACKAGE [схема.]имя COMPILE SPECIFICATION`
или `... COMPILE BODY` с необязательной точкой с запятой. Метод возвращает
схему, имя и часть пакета. Для изменения каталога используйте отдельный
метод `execute_package_ddl`.

### Каталог пакетов в памяти

```rust
use altora_core::{Database, Instance, PackageInvalidation, PackageStatus};

let db = Instance::new(Database::new().unwrap()).unwrap();
let mut owner = db.open_session().unwrap();
let peer = db.open_session().unwrap();
owner.execute_package_ddl(
    "create package app.p as procedure copy_n(n in number, v out number); end;"
).unwrap();
let before = owner.execute_package_ddl(
    "create package body app.p as
       procedure copy_n(n in number, v out number) as begin v := n; end;
     end;"
).unwrap();
assert_eq!(*peer.package_info("app.p").unwrap(), *before);
let after = owner.execute_package_ddl("alter package app.p compile specification").unwrap();
assert_eq!(before.body.as_ref().unwrap().status, PackageStatus::Valid);
assert_eq!(after.body.as_ref().unwrap().invalidation,
           Some(PackageInvalidation::SpecificationChanged));
let repaired = owner.execute_package_ddl("alter package app.p compile body").unwrap();
assert_eq!(repaired.body.as_ref().unwrap().specification_generation,
           Some(repaired.specification.generation));
```

Владелец схемы получает единый снимок обеих частей через `package_info`.
Смена текущей схемы меняет разрешение имён, но не полномочия. Для чужого
и отсутствующего пакета чтение даёт `NO_PACKAGE`. В снимке доступен точный
текст принятого CREATE. Вывод Debug опускает исходники. Сохранённый снимок
остаётся прежним после последующих изменений.

При работе с каталогом проверяйте и результат метода, и статус нужной части.

1. До предварительной фиксации проверяются синтаксис всего оператора и
   поддержка пакетов в базе. На диске для них требуется WAL v3 или v4.
   При отказе транзакция и точки сохранения остаются доступны.
2. После фиксации проверяются занятость базы, владелец и существующие
   определения. Повторный CREATE без OR REPLACE даёт `PACKAGE_EXISTS`.
   Для тела нужна действительная спецификация. При отказе пакет не меняется,
   предыдущая транзакция уже зафиксирована.
3. Принятый текст с семантической ошибкой получает статус `Invalid` и
   диагностику с координатами. Метод возвращает `Ok` со снимком публикации.
   Поколение части меняется при каждой публикации, включая повторный COMPILE.
   Для исправления текста используйте CREATE OR REPLACE. Команда ALTER
   компилирует сохранённый текст в исходной схеме.
4. Замена или повторная компиляция спецификации, удаление таблицы либо
   отзыв Select у владельца делают связанное с ними тело недействительным.
   Снимок сохраняет первую причину, прежнее поколение тела и прежние
   зависимости. После возврата прав или создания одноимённой таблицы
   требуется явная перекомпиляция тела.

### Пакеты на диске

Используйте `Database::create_with_packages(path)` для нового каталога и
`Database::open(path)` для повторного открытия. Обычный `Database::create`
сохраняет прежний формат v2. В типизированной базе используйте
`Database::create_typed(path)` и `Database::open_typed(path)`. Таблица совместимости приведена в
[описании хранилища](storage.md).

После успешной фиксации DDL в [журнале v3 или v4](journal.md#пакеты-wal-v3)
сохранены обе части определения. При открытии базы ядро восстанавливает
планы SELECT с новыми идентификаторами таблиц. Исходники в WAL и снимке
записаны открытым текстом. Ограничьте доступ к каталогу и резервным копиям.
Планы и данные сессий, значения переменных и очередь DBMS_OUTPUT в файлы
не попадают. После сбоя во время фиксации откройте базу и проверьте
поколения через `package_info` до повторной отправки DDL.

### Вызов процедуры в сессии

Владелец схемы может вызвать одну процедуру в блоке
`BEGIN [схема.]пакет.процедура(аргументы); END;`. Для процедуры без аргументов
укажите пустые скобки. При подготовке через `prepare_with_output` блок занимает
одно место в реестре с видом `StatementKind::Output` и без колонок. Для прямого
вызова используйте `prepare_output` и `execute_output`.

```rust
use altora_core::{Database, Instance, OutputBind::{In, Out}, Value::Number};

let db = Instance::new(Database::new().unwrap()).unwrap();
let mut s = db.open_session().unwrap();
s.execute_package_ddl("create package p as
    procedure add_n(x in number, total out number); end;").unwrap();
s.execute_package_ddl("create package body p as
    n number := 0;
    procedure add_n(x in number, total out number) as
    begin n := n + x; total := n; end; end;").unwrap();
s.enable_transactions();
let call = s.prepare_output("begin p.add_n(:x, :total); end;").unwrap();
let args = [In(Number(3)), Out(8)];
assert_eq!(s.execute_output(&call, &args).unwrap(), [Number(3)]);
s.rollback().unwrap();
assert_eq!(s.execute_output(&call, &args).unwrap(), [Number(6)]);
```

Параметры передаются по позиции. Для IN допустимы выражения и повтор одной
привязки совместимого типа. Пустая строка в IN VARCHAR2 означает NULL.
Каждый OUT требует отдельной привязки и начинает
с NULL. Совмещение IN и OUT или повтор OUT даёт `BIND_DIRECTION`. Результат
содержит только OUT в порядке появления. Ширина VARCHAR2 в описании привязки
равна 32 767 байтам, а при передаче в процедуру и записи в переменную действует
объявленная ширина в байтах UTF-8. Для NUMBER нужен буфер от четырёх байт,
для результата вне диапазона i32 — восемь.

Все процедуры одного пакета в сессии разделяют закрытые переменные. Закрытие
плана, COMMIT, ROLLBACK и ROLLBACK TO сохраняют их и очередь DBMS_OUTPUT.
При ошибке или отмене вызова изменения переменных и очереди отбрасываются,
OUT не выдаются. Сессия хранит до 64 экземпляров и до 2 МиБ значений
закрытых переменных. В сумму входят восемь байт на NUMBER, байты UTF-8
для текста и ноль байт для NULL. Превышение даёт `PACKAGE_STATE_LIMIT`.

Имя без схемы разрешается при подготовке. Для отсутствующего и чужого пакета
возвращается `NO_PACKAGE`, для пакета без действительного тела — `INVALID_PACKAGE`.
После замены, повторной компиляции или инвалидирования старый план даёт
`STALE_PACKAGE`. Подготовьте вызов заново после исправления. Новое поколение
начинает с исходных значений, предыдущий вывод остаётся в очереди.

### Диагностика и пределы

`PackageError` содержит часть пакета `part`, код `error.code()`, строку
`line` и столбец `column` в исходном тексте этой части. Нумерация с единицы,
CRLF считается одним переводом строки, столбцы считаются в символах Unicode.
В команде ALTER до распознавания BODY часть по умолчанию равна Specification.

| Условие | Код |
|---|---|
| Более 65 536 байт UTF-8 на одну часть | `SQL_LENGTH` у первого не поместившегося символа |
| NUL или лишний оператор после END | `SYNTAX` |
| Более 64 закрытых переменных в пакете | `PRIVATE_LIMIT` |
| Более 32 параметров или 64 локальных переменных с учётом активных индексов | `PARAM_LIMIT`, `LOCAL_LIMIT` |
| Более 1 024 команд с учётом IF, обеих ветвей, FOR и каждого тела по одному разу, более 32 уровней IF и FOR | `ACTION_LIMIT`, `NESTING_LIMIT` |
| Присваивание или INTO в индекс цикла | `WRITE_TO_INDEX` |
| Более 4 096 выполненных шагов за вызов | `STEP_LIMIT` |
| Нет реализации или повторено имя процедуры | `MISSING_IMPLEMENTATION`, `DUPLICATE_PROCEDURE` |
| Не совпали число, имя, направление или тип параметров | `PARAM_COUNT`, `PARAM_NAME_MISMATCH`, `DIRECTION_MISMATCH`, `TYPE_MISMATCH` |
| Повторено имя переменной, параметра или цели INTO | `DUPLICATE_NAME` |
| Попытка записи в IN или использование привязки | `WRITE_TO_IN`, `BIND_IN_PACKAGE` |
| Не указана схема таблицы, неизвестно имя столбца или переменной | `TABLE_SCHEMA_REQUIRED`, `UNKNOWN_NAME` |
