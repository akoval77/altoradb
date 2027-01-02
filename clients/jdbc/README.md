# JDBC для AltoraDB

Модуль Java 17 реализует клиентскую часть [локального протокола v6–v12](../../server/altorad/README.md). Для работы нужны только стандартные библиотеки Java. Драйвер 0.1 поддерживает часть JDBC для двух и более независимых соединений. Типы данных, схемы, таблицы, столбцы и первичные ключи доступны через DatabaseMetaData. Проверка DBeaver остаётся отдельной задачей.

Используйте только изолированный стенд с искусственными данными. В сервере пока нет аутентификации и шифрования. Клиент соединяется напрямую с 127.0.0.1. Не записывайте в журналы содержимое кадров, SQL, значения привязок, результаты или секрет отмены.

## Проверка

На Linux нужны Make, zip, JDK 17 или новее и Rust с Cargo для сборки сервера. Из корня проекта запустите

```sh
make -C clients/jdbc check
```

Можно указать исполняемые файлы в переменных Make `JAVAC`, `JAVA`, `ZIP` и `CARGO`. Цель `all` собирает классы с `--release 17` и упаковывает их с регистрацией сервиса в `clients/jdbc/build/altoradb-jdbc.jar`. Тесты используют именно этот JAR. Цель `clean` удаляет каталог сборки Java.

- `test` использует подставной TCP-сервер. Тесты проверяют согласование версии, форматы ответов, границы чисел, UTF-8, ложные номера запросов, обрыв ответа на COMMIT и независимость отмены от результата выполнения. Отдельно моделируются отказ автофиксации и отката, потеря ответа, а также одинаковые коды ошибок DDL до и после неявной фиксации.
- `integration` собирает altorad, запускает его на свободном порту с пустой базой в памяти или временной базой на диске и останавливает после проверки. Две сессии сверяют описание колонок, привязки, выборку по одной строке, видимость до и после COMMIT и ROLLBACK, конфликт ключей, отмену ожидания блокировки и освобождение ресурсов. Проверка DatabaseMetaData сопоставляет метаданные с SQL и контрольным примером ALT-54, включая чтение нескольких порций и изменение структуры таблицы во второй сессии. Тесты сверяют текущую схему с владельцем таблицы, созданной без префикса, проверяют 18 столбцов описания типов, границы параметров DDL, сохранение точки отката и закрытие снимков.
- `check` запускает обе проверки.

## Подключение

Соберите JAR командой `make -C clients/jdbc` и добавьте его в classpath. DriverManager находит `org.altoradb.jdbc.AltoraDriver` через `META-INF/services/java.sql.Driver`. Укажите вместо `port` число из строки READY [сервера](../../server/altorad/README.md). Принимается только URL вида `jdbc:altoradb://127.0.0.1:48271` с портом 1–65535. Оставьте имя и пароль пустыми. Допустимо имя ALTORA, одинаковое для всех сессий. Тайм-аут подключения и чтения составляет 60 секунд.

### Процедура пакета в v12

В изолированной тестовой среде из корня проекта выполните

```sh
cargo run --locked --manifest-path server/altorad/Cargo.toml -- --port 0 --typed-memory --allow-package-ddl
```

В примере ниже `port` — порт из строки READY. Нужен драйвер `clients/jdbc/build/altoradb-jdbc.jar` в classpath. Версия 12 выбирается явно, без свойства protocolExtensions и понижения версии. Для обычных запросов в v12 доступны возможности v11 с обоими расширениями предикатов. На диске используйте [типизированную базу](../../server/altorad/README.md#протокол-версии-12) с тем же флагом. Без него сервер отклоняет v12. Флаг открывает изменение пакетов для всех локальных клиентов v12.

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "12");
String url = "jdbc:altoradb://127.0.0.1:" + port;
try (var c = java.sql.DriverManager.getConnection(url, options);
     var ddl = c.createStatement()) {
    c.setAutoCommit(false);
    ddl.execute("CREATE PACKAGE altora.tally AS PROCEDURE add_n(x IN NUMBER, total OUT NUMBER); END;");
    if (ddl.getWarnings() != null) throw ddl.getWarnings();
    ddl.execute("CREATE PACKAGE BODY altora.tally AS n NUMBER := 0; "
            + "PROCEDURE add_n(x IN NUMBER, total OUT NUMBER) AS "
            + "BEGIN n := n + x; total := n; END; END;");
    if (ddl.getWarnings() != null) throw ddl.getWarnings();
    try (var call = c.prepareCall("BEGIN altora.tally.add_n(?, ?); END;")) {
        call.setLong(1, 3);
        call.registerOutParameter(2, java.sql.Types.NUMERIC);
        call.execute();
        if (call.getLong(2) != 3 || call.wasNull()) throw new AssertionError();
    }
}
```

Передавайте каждую часть отдельно без разделителя `/`. Проверьте предупреждение сразу после каждой команды. При INVALID драйвер возвращает SQLWarning с кодом и позицией ошибки. Исправьте определение через CREATE OR REPLACE и заново подготовьте вызов. Старый план может вернуть STALE_PACKAGE. Ошибка DDL после предварительной фиксации может оставить прежние изменения уже записанными.

У процедуры с двумя позициями сначала идёт IN NUMBER, затем OUT NUMBER.
Для 3–6 позиций допустимы NUMBER и VARCHAR2 в любом порядке. Нужны хотя бы
один IN и один OUT. Параметры IN OUT не поддерживаются. Для NUMBER доступен
диапазон знакового i64. Передайте NULL через `setNull(1, Types.NUMERIC)`
и проверяйте `wasNull()` сразу после чтения OUT.

В `prepareCall` укажите один вызов процедуры либо одно
[присваивание результата функции](#публичная-функция-пакета-в-v12).
Имя схемы можно опустить. Комментарии, литералы, произвольные блоки
и перегрузки не поддерживаются. Переменные пакета принадлежат сессии,
переживают ROLLBACK и сбрасываются при перезапуске. Определение пакета
с одними публичными процедурами можно сохранить на диске.
[Сквозной тест](src/test/java/org/altoradb/jdbc/PackageServerTest.java) проверяет состояние пакета, а [тест кадров P/E/R](src/test/java/org/altoradb/jdbc/CallPeerTest.java) проверяет допустимые сигнатуры.

### Чтение остатка через SELECT INTO

Пример для пустой типизированной базы с включённым режимом v12 из предыдущего раздела. Параметры `url` и `options` те же. У процедуры две выходные позиции. По позиции 2 доступно количество, а по позиции 4 — название товара или переданное сообщение, если остаток равен нулю.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.stock(id number, qty number, label varchar2(16))");
    String signature = "procedure lookup(p_id in number, p_qty out number, "
            + "p_empty in varchar2(16), p_text out varchar2(16))";
    s.execute("create package altora.inventory as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("create package body altora.inventory as " + signature + " as "
            + "v_qty number; v_label varchar2(16); begin "
            + "select qty, label into v_qty, v_label from altora.stock where id = p_id; "
            + "p_qty := v_qty; "
            + "if v_qty = 0 then p_text := p_empty; else p_text := v_label; end if; end; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.executeUpdate("insert into altora.stock values (1,7,'чай')");
    s.executeUpdate("insert into altora.stock values (2,0,'кофе')");
    c.commit();
    try (var p = c.prepareCall("begin altora.inventory.lookup(?, ?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(4, java.sql.Types.VARCHAR);
        p.setString(3, "нет");
        for (long id : new long[]{1, 2}) {
            p.setLong(1, id);
            p.execute();
            String label = p.getString(4);
            long qty = p.getLong(2);
            if (p.wasNull() || qty != (id == 1 ? 7 : 0)
                    || !(id == 1 ? "чай" : "нет").equals(label)) throw new AssertionError();
        }
    }
}
```

Нумерация с единицы учитывает все позиции. Зарегистрируйте каждый OUT и задайте каждый IN до вызова. Для SQL NULL укажите `setNull` с типом соответствующей позиции. Пустое сообщение также передаётся как NULL. После `getLong` проверяйте `wasNull()`, чтобы отличить NULL от нулевого остатка. Метод относится к последнему прочитанному OUT. Метод `clearParameters()` сохраняет регистрацию выходов, очищает входы и предыдущий результат. После ошибки исполнения прежние выходные значения недоступны.

В протоколе лимит VARCHAR2 для вызова равен 32 767 байтам UTF-8. Объявление параметра может задавать более строгий предел. Здесь 16 байт вмещают восемь русских букв по два байта. Лимит табличного DML остался равным 4 000 байтам. [Интеграционный тест](src/test/java/org/altoradb/jdbc/InventoryServerTest.java) проверяет обе длины вызова, чтение после изменения, отката и фиксации, замену тела пакета и повторное открытие базы.

### Сводка в цикле FOR

Выполните следующий пример после примера с остатками на том же сервере.
В таблице уже есть две строки. Добавим ещё две и пройдём от последнего
номера к первому. Если остаток положительный, прибавим его к сумме и
запомним название. Так в конце останется товар с наименьшим подходящим
номером. Для пустого диапазона вернётся переданное сообщение.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    String signature = "procedure totals(p_last in number, p_total out number, "
            + "p_empty in varchar2(16), p_first out varchar2(16))";
    s.execute("create package altora.stock_report as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("create package body altora.stock_report as " + signature + " as "
            + "v_qty number; v_label varchar2(16); v_total number := 0; begin "
            + "p_first := p_empty; for i in reverse 1..p_last loop "
            + "select qty, label into v_qty, v_label from altora.stock where id = i; "
            + "if v_qty > 0 then v_total := v_total + v_qty; p_first := v_label; "
            + "end if; end loop; p_total := v_total; end; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.executeUpdate("insert into altora.stock values (3,null,'сок')");
    s.executeUpdate("insert into altora.stock values (4,5,'мёд')");
    c.commit();
    try (var p = c.prepareCall("begin altora.stock_report.totals(?, ?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(4, java.sql.Types.VARCHAR);
        p.setLong(1, 4);
        p.setString(3, "нет");
        p.execute();
        if (p.getLong(2) != 12 || !"чай".equals(p.getString(4))) throw new AssertionError();
    }
}
```

Пример требует ровно одну строку на каждый номер в диапазоне. Пропуск
приводит к NO_DATA_FOUND, повтор номера к TOO_MANY_ROWS. Ошибка прерывает
вызов, оба результата недоступны. После отката удаления строки к точке
сохранения тот же вызов можно повторить. [Интеграционный тест](src/test/java/org/altoradb/jdbc/StockReportServerTest.java)
также проверяет предупреждение компилятора и вызов после перезапуска.
На все итерации, инициализаторы и другие действия процедуры вместе отведено
[4 096 шагов](../../server/core/packages.md#целочисленный-цикл-for).

### Обработка исключений при поиске

Выполните этот пример после сводки на том же сервере. Теперь процедура
возвращает признак результата отдельно от количества. Если нашлась ровно
одна строка с пустым остатком, получим `found` и NULL. Если строк нет,
получим `missing` и NULL. Если строк несколько, получим `many` и NULL.
Все три случая завершаются успешно.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    String signature = "procedure lookup(k in number, amount out number, status out varchar2(16))";
    s.execute("create package altora.stock_status as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("create package body altora.stock_status as " + signature + " as begin "
            + "select qty into amount from altora.stock where id = k; status := 'found'; "
            + "exception when no_data_found then amount := null; status := 'missing'; "
            + "when too_many_rows then amount := null; status := 'many'; end; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    try (var p = c.prepareCall("begin altora.stock_status.lookup(?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(3, java.sql.Types.VARCHAR);
        var point = c.setSavepoint("S");
        s.executeUpdate("insert into altora.stock values (4,1,'сахар')");
        for (long id : new long[]{2, 3, 9, 4}) {
            p.setLong(1, id);
            p.execute();
            long qty = p.getLong(2);
            boolean isNull = p.wasNull();
            String expected = id == 9 ? "missing" : id == 4 ? "many" : "found";
            if (qty != 0 || isNull != (id != 2) || !expected.equals(p.getString(3))) {
                throw new AssertionError();
            }
        }
        c.rollback(point);
        p.execute();
        if (p.getLong(2) != 5 || !"found".equals(p.getString(3))) throw new AssertionError();
    }
}
```

После отката дубликата повторный вызов использует тот же ключ и тот же
подготовленный план. Вызов с NULL вместо ключа даёт ошибку TYPE_MISMATCH
в числовом фильтре. [Интеграционный тест](src/test/java/org/altoradb/jdbc/StockStatusServerTest.java)
проверяет, что оба OUT после такой ошибки недоступны, и повторяет поиск
после открытия сохранённой базы. Подробнее об [исполнении обработчиков](../../server/core/packages.md#обработчики-исключений).

### Поиск в цикле WHILE

Продолжим на той же таблице. Временно обнулим первый остаток и добавим
дубликат четвёртого ключа. Поиск до третьего ключа пропустит нулевые
остатки и NULL. При границе 4 сработает обработчик дубликата. После
отката изменений первый же товар окажется в наличии.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    String signature = "procedure first_available(u in number, k out number, status out varchar2(16))";
    s.execute("create package altora.stock_search as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("create package body altora.stock_search as " + signature + " as "
            + "i number := 1; amount number; begin k := null; status := 'нет'; "
            + "while i <= u loop select qty into amount from altora.stock where id = i; "
            + "if amount > 0 then k := i; status := 'найден'; end if; "
            + "exit when amount > 0; i := i+1; end loop; "
            + "exception when no_data_found then k := null; status := 'пропуск'; "
            + "when too_many_rows then k := null; status := 'дубль'; end; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    try (var p = c.prepareCall("begin altora.stock_search.first_available(?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(3, java.sql.Types.VARCHAR);
        var point = c.setSavepoint("S");
        s.executeUpdate("update altora.stock set qty = 0 where id = 1");
        s.executeUpdate("insert into altora.stock values (4,1,'сахар')");
        for (long limit : new long[]{3, 4}) {
            p.setLong(1, limit);
            p.execute();
            p.getLong(2);
            if (!p.wasNull()) throw new AssertionError();
            String expected = limit == 3 ? "нет" : "дубль";
            if (!expected.equals(p.getString(3))) throw new AssertionError();
        }
        c.rollback(point);
        p.execute();
        long key = p.getLong(2);
        if (p.wasNull() || key != 1 || !"найден".equals(p.getString(3))) throw new AssertionError();
    }
}
```

[Интеграционный тест](src/test/java/org/altoradb/jdbc/StockSearchServerTest.java)
проверяет также пропущенный ключ и повторный вызов после открытия базы.
[Правила WHILE и EXIT WHEN](../../server/core/packages.md#цикл-while-и-выход-по-условию)
объясняют расход шагов при выходе из вложенного цикла.

### Чтение пакета через JDBC v12

Чтобы открыть [словарь пакетов](../../server/altorad/README.md#чтение-словаря-пакетов), после режима хранения передайте серверу `--allow-package-ddl --package-dictionary` при каждом запуске. Выберите JDBC v12 как для публикации. Содержимое словаря читается обычными запросами. Например, на базе с пакетом поиска можно получить строки обеих частей.

```sql
select type, line, piece, text from user_source where name = 'STOCK_SEARCH'
```

Группируйте строки по схеме и части, затем сортируйте по LINE и PIECE на стороне клиента. TEXT уже включает разделители строк. Для нескольких схем добавьте в выборку SCHEMA_NAME. Каталог отражает состояние на момент `executeQuery()`. Повторный вызов того же PreparedStatement получает текущую версию.

[Интеграционный тест](src/test/java/org/altoradb/jdbc/PackageDictionaryServerTest.java)
из `make -C clients/jdbc check` на Java 17 читает результат по одной строке, заменяет тело с другого соединения и проверяет обе версии. До исправления и после двух перезапусков сверяются исходники, состояния частей, диагностика и параметры. Вывод DBMS_OUTPUT проверяет отдельный тест TCP v12.

### Проверка остатков

Выполните пример после поиска в цикле WHILE на том же сервере. Пакет
ищет первый товар с неизвестным или неположительным остатком. Изначально
у второго товара нулевой остаток. После изменения на положительный первым
потребует внимания третий товар с NULL. После отката снова найдётся второй.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    String signature = "procedure first_issue(u in number, k out number, "
            + "note in varchar2(16), reason out varchar2(16))";
    s.execute("create package altora.stock_check as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("create package body altora.stock_check as " + signature + " as "
            + "i number := 1; amount number; begin k := null; reason := null; "
            + "while reason is null loop exit when u is null; exit when i > u; "
            + "select qty into amount from altora.stock where id = i; "
            + "if amount is null then if note is not null then reason := note; "
            + "else reason := 'пересчёт'; end if; "
            + "elsif amount < 0 then reason := 'минус'; "
            + "elsif amount <= 0 then reason := 'нет'; else i := i+1; end if; "
            + "end loop; if reason is not null then k := i; end if; "
            + "exception when no_data_found then reason := 'пропуск'; "
            + "when too_many_rows then reason := 'дубль'; end; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    try (var p = c.prepareCall("begin altora.stock_check.first_issue(?, ?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(4, java.sql.Types.VARCHAR);
        p.setLong(1, 4);
        p.setString(3, "");
        var point = c.setSavepoint("S");
        for (int step = 0; step < 3; step++) {
            if (step == 1) s.executeUpdate("update altora.stock set qty = 5 where id = 2");
            if (step == 2) c.rollback(point);
            p.execute();
            long key = p.getLong(2);
            if (p.wasNull() || key != (step == 1 ? 3 : 2)) throw new AssertionError();
            String reason = p.getString(4);
            String expected = step == 1 ? "пересчёт" : "нет";
            if (p.wasNull() || !expected.equals(reason)) throw new AssertionError();
        }
    }
}
```

[Интеграционный тест](src/test/java/org/altoradb/jdbc/StockCheckServerTest.java)
также проверяет отрицательный остаток, пропущенный ключ, дубликат и вызов после
перезапуска. Подробнее об [условиях процедуры](../../server/core/packages.md#проверка-null-и-выбор-ветви-elsif).

### Выбор склада

На том же тестовом сервере создайте таблицу складов. Для заказа на пять
единиц первый склад закрыт, у второго нет сведений о блокировке, третий
свободен и ждёт поставку. Четвёртый готов отгрузить заказ сейчас.
Ищем первый подходящий склад по номеру. Поставку на третьем складе
учитываем даже при неизвестном остатке, если она покрывает заказ целиком.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.sites (id number, qty number, hold number, due number)");
    String signature = "procedure first_site(p_last in number, p_id out number, "
            + "p_need in number, p_mode out varchar2(16))";
    s.execute("create package altora.fulfillment as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create package body altora.fulfillment as
            %s as
              i number := 1; v_qty number; v_hold number; v_due number;
            begin
              while p_id is null and i <= p_last loop
                exit when p_need is null or p_need <= 0;
                select qty, hold, due into v_qty, v_hold, v_due
                  from altora.sites where id = i;
                if not (v_qty < p_need or v_hold > 0) then
                  p_id := i; p_mode := 'сейчас';
                elsif v_hold = 0 and (v_qty is null and v_due >= p_need
                                      or v_qty + v_due >= p_need) then
                  p_id := i; p_mode := 'позже';
                else
                  i := i + 1;
                end if;
              end loop;
            exception
              when no_data_found then p_mode := 'пропуск';
              when too_many_rows then p_mode := 'дубль';
            end;
        end;
        """.formatted(signature));
    if (s.getWarnings() != null) throw s.getWarnings();
    s.executeUpdate("insert into altora.sites values (1, 9223372036854775807, 1, 1)");
    s.executeUpdate("insert into altora.sites values (2, 5, null, 0)");
    s.executeUpdate("insert into altora.sites values (3, null, 0, 5)");
    s.executeUpdate("insert into altora.sites values (4, 5, 0, 0)");
    c.commit();
    try (var p = c.prepareCall("begin altora.fulfillment.first_site(?, ?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(4, java.sql.Types.VARCHAR);
        p.setLong(1, 4);
        p.setLong(3, 5);
        var point = c.setSavepoint("before_change");
        for (int step = 0; step < 3; step++) {
            if (step == 1) s.executeUpdate("update altora.sites set due = 4 where id = 3");
            if (step == 2) c.rollback(point);
            p.execute();
            long site = p.getLong(2);
            if (p.wasNull() || site != (step == 1 ? 4 : 3)) throw new AssertionError();
            String mode = p.getString(4);
            if (p.wasNull() || !(step == 1 ? "сейчас" : "позже").equals(mode)) {
                throw new AssertionError();
            }
        }
    }
}
```

Когда поставка уменьшается до четырёх единиц, процедура выбирает склад 4.
После отката снова выбирает склад 3. На первом складе проверка блокировки
в ELSIF пропускает сложение, которое вызвало бы переполнение.
[Интеграционный тест](src/test/java/org/altoradb/jdbc/FulfillmentServerTest.java)
проверяет также ошибки поиска, замену тела и повторное открытие базы.
Подробнее о [составных условиях](../../server/core/packages.md#составные-условия).

### Сверка остатков

Создайте отдельную таблицу для сверки на том же сервере. На четырёх
позициях есть два положительных остатка, один неизвестный остаток
и один пропуск. Отсутствующую строку считаем отдельно. При дубликате
отбрасываем оба счётчика, чтобы не принять неполную сумму за итог.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.audit_items (id number, qty number)");
    String signature = "procedure audit_stock(p_last in number, p_total out number, p_gaps out number)";
    s.execute("create package altora.audit_api as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create package body altora.audit_api as
          %s as
          begin
            p_total := 0;
            p_gaps := 0;
            for i in 1..p_last loop
              declare
                v_qty number;
              begin
                select qty into v_qty from altora.audit_items where id = i;
                if v_qty is null or v_qty <= 0 then continue; end if;
                p_total := p_total + v_qty;
              exception
                when no_data_found then p_gaps := p_gaps + 1;
              end;
            end loop;
          exception
            when too_many_rows then p_total := null; p_gaps := null;
          end;
        end;
        """.formatted(signature));
    if (s.getWarnings() != null) throw s.getWarnings();
    s.executeUpdate("insert into altora.audit_items values (1,3)");
    s.executeUpdate("insert into altora.audit_items values (3,null)");
    s.executeUpdate("insert into altora.audit_items values (4,7)");
    c.commit();
    try (var p = c.prepareCall("begin altora.audit_api.audit_stock(?, ?, ?); end;")) {
        p.setLong(1, 4);
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(3, java.sql.Types.NUMERIC);
        p.execute();
        if (p.getLong(2) != 10 || p.wasNull()) throw new AssertionError();
        if (p.getLong(3) != 1 || p.wasNull()) throw new AssertionError();
    }
}
```

Во [встроенной проверке](src/test/java/org/altoradb/jdbc/StockAuditServerTest.java)
эта процедура входит в свой пакет inventory на отдельной базе.
Там же проверяются дубликат, откат, устаревший вызов после замены тела
и открытие базы без повторного создания пакета.

### Расчёт скидки с локальной функцией и процедурой

Выполните пример на пустой типизированной базе с `--allow-package-ddl`.
Используйте `url` и `options` из [примера v12](#процедура-пакета-в-v12).
Через JDBC вызывается только `quote`. Внутри неё `apply_rate` читает
ставку, а `discounted` вычисляет сумму после скидки.

Если строки нет, обработчик `NO_DATA_FOUND` вызывает функцию без второго
аргумента. Функция применяет ставку 5 % по умолчанию. Если строка есть и ставка равна `NULL`,
процедура передаёт `NULL` явно. Результат тоже будет `NULL`.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.rates(code number, pct number)");
    String signature = "procedure quote(p_amount in number, p_code in number, p_net out number)";
    s.execute("create package altora.pricing as " + signature + "; end pricing;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create or replace package body altora.pricing as
          %s as
            function discounted(x in number, pct in number default 5) return number is
            begin
              return x - x * pct / 100;
            end discounted;
            procedure apply_rate(a in number, k in number, z out number) as
              r number;
            begin
              select pct into r from altora.rates where code = k;
              z := discounted(pct => r, x => a);
            exception
              when no_data_found then z := discounted(a);
            end apply_rate;
          begin
            apply_rate(p_amount, p_code, z => p_net);
          end quote;
        end pricing;
        """.formatted(signature));
    if (s.getWarnings() != null) throw s.getWarnings();
    s.executeUpdate("insert into altora.rates values (1,0)");
    s.executeUpdate("insert into altora.rates values (2,20)");
    s.executeUpdate("insert into altora.rates values (3,null)");
    c.commit();

    try (var p = c.prepareCall("begin altora.pricing.quote(?, ?, ?); end;")) {
        p.registerOutParameter(3, java.sql.Types.NUMERIC);
        p.setLong(1, 100);
        long[] codes = {9, 1, 2, 3};
        Long[] expected = {95L, 100L, 80L, null};
        for (int i = 0; i < codes.length; i++) {
            p.setLong(2, codes[i]);
            p.execute();
            long value = p.getLong(3);
            Long net = p.wasNull() ? null : value;
            if (!java.util.Objects.equals(net, expected[i])) throw new AssertionError();
        }

        var before = c.setSavepoint("before_duplicate");
        s.executeUpdate("insert into altora.rates values (2,10)");
        p.setLong(2, 2);
        try {
            p.execute();
            throw new AssertionError("Ожидался дубликат ставки");
        } catch (org.altoradb.jdbc.V6Session.ServerError e) {
            if (!"TOO_MANY_ROWS".equals(e.code())) throw e;
        }
        c.rollback(before);
        p.execute();
        long value = p.getLong(3);
        if (p.wasNull() || value != 80) throw new AssertionError();
    }
}
```

Целочисленное деление в AltoraDB требует точного результата. Для суммы
99 и кода 9 вычисление скидки даёт ошибку `FRACTIONAL_RESULT`. При ошибке
прежнее значение OUT становится недоступным. Попытка прочитать его до
следующего успешного вызова даёт SQLState `HY010`.

[Интеграционный тест](src/test/java/org/altoradb/jdbc/DiscountServerTest.java)
также проверяет предупреждение `UNKNOWN_NAME` при неверном имени аргумента,
отказ `STALE_PACKAGE` после замены тела и повторный расчёт после открытия
сохранённой базы без нового DDL.

### Складские остатки через курсорный FOR

Цикл проходит по существующим строкам. Количество итераций не зависит от
расстояния между номерами товаров. Каждое вхождение повторяющегося номера
считается отдельно. Строки с NULL входят в количество, но не в сумму.
Для пустой выборки процедура возвращает два нуля и NULL в третьем выходе.

Запустите пример с `url` и `options` из [примера v12](#процедура-пакета-в-v12)
на типизированной базе с `--allow-package-ddl`. Таблица называется
`cursor_stock`, чтобы пример можно было запускать после предыдущих.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.cursor_stock(id number, qty number)");
    String signature = "procedure totals(p_last in number, p_rows out number, "
                     + "p_total out number, p_first out number)";
    s.execute("create package altora.stock_cursor as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create package body altora.stock_cursor as
          %s as
          begin
            p_rows := 0;
            p_total := 0;
            p_first := null;
            if p_last is not null then
              for r in (select id, qty from altora.cursor_stock
                        where id <= p_last order by id asc) loop
                if p_rows = 0 then p_first := r.id; end if;
                p_rows := p_rows + 1;
                if r.qty is null then continue; end if;
                p_total := p_total + r.qty;
              end loop;
            end if;
          end totals;
        end stock_cursor;
        """.formatted(signature));
    if (s.getWarnings() != null) throw s.getWarnings();
    for (String row : new String[]{"4,7", "9,null", "1,3", "12,0", "1000000,-1"}) {
        s.executeUpdate("insert into altora.cursor_stock values (" + row + ")");
    }
    c.commit();
    try (var p = c.prepareCall("begin altora.stock_cursor.totals(?, ?, ?, ?); end;")) {
        for (int i = 2; i <= 4; i++) p.registerOutParameter(i, java.sql.Types.NUMERIC);
        for (long last : new long[]{1000000, 0}) {
            p.setLong(1, last);
            p.execute();
            Long[] expected = last == 0 ? new Long[]{0L, 0L, null} : new Long[]{5L, 9L, 1L};
            for (int i = 2; i <= 4; i++) {
                long value = p.getLong(i);
                Long actual = p.wasNull() ? null : value;
                if (!java.util.Objects.equals(actual, expected[i - 2])) throw new AssertionError();
            }
        }
    }
}
```

[Приёмочный тест](src/test/java/org/altoradb/jdbc/StockCursorServerTest.java)
проверяет повтор ключа, откат, замену направления сортировки и открытие
сохранённой базы. После замены тела используйте новый CallableStatement.

### Проверка зоны по типу столбца

Процедура `stock_pick.preview` выбирает первый по номеру товар с достаточным
остатком. С помощью [`%TYPE`](../../server/core/packages.md#тип-переменной-по-столбцу)
она проверяет, поместятся ли номер и зона в лист отбора, оставляя лист пустым.
Оба результата равны NULL, если количество не задано, неположительно или
подходящего товара нет. Для товара без зоны процедура подставляет «вход».

Используйте `url` и `options` из [примера v12](#процедура-пакета-в-v12).
Для совместимости с предыдущими примерами таблица остатков называется
`pick_stock`. Запускайте код в тестовой базе. Он пересоздаёт пустой лист
`pick_list`, чтобы изменить ширину зоны с 8 до 12 байт UTF-8.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.pick_stock(id number primary key, qty number, zone varchar2(16))");
    String list = "create table altora.pick_list(stock_id number not null, zone varchar2(%d))";
    s.execute(list.formatted(8));
    for (String row : new String[]{"4,7,null", "9,12,'север'", "1,3,'юг'", "2,null,'запад'"}) {
        s.executeUpdate("insert into altora.pick_stock values (" + row + ")");
    }
    c.commit();
    String signature = "procedure preview(p_need in number, p_id out number, p_zone out varchar2(16))";
    s.execute("create package altora.stock_pick as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create package body altora.stock_pick as
          @signature@ as
            v_id altora.pick_list.stock_id%TYPE;
            v_zone altora.pick_list.zone%TYPE;
          begin
            p_id := null;
            p_zone := null;
            if p_need > 0 then
              for r in (select id, zone from altora.pick_stock
                        where qty >= p_need order by id asc) loop
                v_id := r.id;
                v_zone := r.zone;
                if v_zone is null then v_zone := 'вход'; end if;
                p_id := v_id;
                p_zone := v_zone;
                exit when v_id is not null;
              end loop;
            end if;
          end preview;
        end stock_pick;
        """.replace("@signature@", signature));
    if (s.getWarnings() != null) throw s.getWarnings();

    String call = "begin altora.stock_pick.preview(?, ?, ?); end;";
    try (var p = c.prepareCall(call)) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(3, java.sql.Types.VARCHAR);
        p.setLong(1, 4);
        p.execute();
        if (p.getLong(2) != 4 || p.wasNull()) throw new AssertionError();
        if (!"вход".equals(p.getString(3)) || p.wasNull()) throw new AssertionError();
        p.setLong(1, 8);
        try {
            p.execute();
            throw new AssertionError("Ожидался STRING_LENGTH");
        } catch (org.altoradb.jdbc.V6Session.ServerError e) {
            if (!"STRING_LENGTH".equals(e.code())) throw e;
        }
    }
    s.execute("drop table altora.pick_list");
    s.execute(list.formatted(12));
    s.execute("alter package altora.stock_pick compile body");
    if (s.getWarnings() != null) throw s.getWarnings();
    try (var p = c.prepareCall(call)) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(3, java.sql.Types.VARCHAR);
        p.setLong(1, 8);
        p.execute();
        if (p.getLong(2) != 9 || p.wasNull()) throw new AssertionError();
        if (!"север".equals(p.getString(3)) || p.wasNull()) throw new AssertionError();
    }
}
```

Строка «вход» занимает 8 байт, «север» — 10. При первом запросе восьми единиц
присваивание `v_zone := r.zone` завершается ошибкой STRING_LENGTH.
После DROP старый план возвращает STALE_PACKAGE. В обоих случаях чтение
любого OUT даёт SQLState HY010. После пересоздания листа подготовка вызова
даёт INVALID_PACKAGE до явной перекомпиляции тела. Параметр `p_zone`
сохраняет ширину 16 байт после перекомпиляции.

[Сквозной тест](src/test/java/org/altoradb/jdbc/StockPickServerTest.java)
использует два соединения и сервер с флагами `--allow-package-ddl --package-dictionary`
при создании базы через `--create-typed DIR` и при открытии через `--open-typed DIR`.
Для опечатки `altora.pick_list.absent%TYPE` тест получает SQLWarning
(SQLState 01000) и сверяет позицию ошибки с USER_ERRORS и текстом в USER_SOURCE. После исправления
и повторного открытия проверяет USER_ARGUMENTS, оба выхода и пустой лист.

### Свободный остаток по складской записи

Из семи единиц товара две уже отложены. Процедура `stock_quote.check_pick`
вычитает их в [локальной записи %ROWTYPE](../../server/core/packages.md#локальная-запись-по-таблице).
Для заказа на пять единиц она вернёт `5` и «готово». Вызов ничего не резервирует.

Используйте `url` и `options` из [примера v12](#процедура-пакета-в-v12).
Чтобы на одном сервере можно было выполнить все примеры, здесь таблица
называется `quote_stock`. У неё нет уникального ключа, поэтому поиск по
номеру ячейки может вернуть несколько строк.

```java
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.quote_stock(id number not null, qty number, "
            + "held number, zone varchar2(16))");
    for (String row : new String[]{"1,7,2,'юг'", "2,5,5,'юг'", "3,null,0,'юг'",
            "4,7,0,null", "6,2,0,'юг'", "6,3,0,'север'"}) {
        s.executeUpdate("insert into altora.quote_stock values (" + row + ")");
    }
    c.commit();
    String signature = "procedure check_pick(p_id in number, p_free out number, "
            + "p_need in number, p_status out varchar2(16))";
    s.execute("create package altora.stock_quote as " + signature + "; end;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
        create package body altora.stock_quote as
          @signature@ as
            v_bin altora.quote_stock%ROWTYPE;
          begin
            p_free := null;
            if p_id is null or p_id <= 0 or p_need is null or p_need <= 0 then
              p_status := 'ввод';
            else
              select * into v_bin from altora.quote_stock where id = p_id;
              if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                 or v_bin.held < 0 or v_bin.held > v_bin.qty then
                p_status := 'сверка';
              else
                v_bin.qty := v_bin.qty - v_bin.held;
                p_free := v_bin.qty;
                if v_bin.qty < p_need then p_status := 'мало';
                elsif v_bin.zone is null then p_status := 'без зоны';
                else p_status := 'готово'; end if;
              end if;
            end if;
          exception
            when no_data_found then p_status := 'пропуск';
            when too_many_rows then p_status := 'дубль';
          end check_pick;
        end stock_quote;
        """.replace("@signature@", signature));
    if (s.getWarnings() != null) throw s.getWarnings();

    try (var p = c.prepareCall("begin altora.stock_quote.check_pick(?, ?, ?, ?); end;")) {
        p.registerOutParameter(2, java.sql.Types.NUMERIC);
        p.registerOutParameter(4, java.sql.Types.VARCHAR);
        p.setLong(3, 5);
        Long[] quantities = {5L, 0L, null, 7L, null, null};
        String[] statuses = {"готово", "мало", "сверка", "без зоны", "пропуск", "дубль"};
        for (int i = 0; i < quantities.length; i++) {
            p.setLong(1, i + 1);
            p.execute();
            long free = p.getLong(2);
            Long quantity = p.wasNull() ? null : free;
            String status = p.getString(4);
            if (p.wasNull() || !statuses[i].equals(status)
                    || !java.util.Objects.equals(quantities[i], quantity)) throw new AssertionError();
        }
    }
}
```

Для ячейки 2 свободно ноль единиц, для ячейки 3 количество неизвестно.
В обоих случаях `getLong(2)` вернёт 0. Вызовите `wasNull()` сразу после
чтения, до обращения к статусу в позиции 4.

[Сквозной тест](src/test/java/org/altoradb/jdbc/StockQuoteServerTest.java)
использует `altora.stock` в отдельной типизированной базе и два соединения v12.
Запуски с `--create-typed DIR` и `--open-typed DIR` требуют флагов
`--allow-package-ddl --package-dictionary` для проверки пакета и его словаря.
Тест сверяет предупреждение SQLState 01000 при опечатке `v_bin.absent`
с USER_ERRORS и USER_SOURCE, затем проверяет USER_ARGUMENTS после исправления.
Когда первое соединение заменяет условие на `v_bin.qty <= p_need`,
старый вызов во втором соединении даёт STALE_PACKAGE, чтение обоих OUT
даёт HY010. Подготовьте новый CallableStatement. Теперь при пяти свободных
единицах для заказа на пять ответ «мало», для заказа на четыре — «готово».
Правило сохраняется после повторного открытия базы.

### Регистрация заявки на отбор

[Сквозной тест на Java 17](src/test/java/org/altoradb/jdbc/PickRequestServerTest.java)
запускает на изолированном стенде
`altorad --port 0 --create-typed DIR --allow-package-ddl --package-dictionary --allow-package-insert`.
Последний флаг разрешает вызовы процедур с INSERT всем локальным клиентам v12.
Без него вызов вернёт `PACKAGE_INSERT_DISABLED`, даже если тело уже сохранено.
Словарь нужен здесь для проверки диагностики и параметров.

**В обоих соединениях вызовите `setAutoCommit(false)` до работы с заявками.**
Режим JDBC не передаётся серверу. При стандартном `autoCommit=true` сервер
может принять вставку из пакета, а `CallableStatement.execute()` не отправит
COMMIT. Тогда следующая обычная команда DML с автофиксацией или неявная
фиксация перед DDL может заодно подтвердить заявку. Переход с ручной
фиксации на автоматическую также вызывает COMMIT. Установите и исправьте
пакет до создания точек сохранения.

В тесте опечатка `v_zon` в VALUES даёт SQLWarning с SQLState 01000.
Сверьте строку, столбец и код UNKNOWN_NAME с USER_ERRORS, исправьте имя
на `v_zone` и проверьте USER_ARGUMENTS. Для
`begin altora.pick_api.submit(?, ?, ?, ?); end;` задайте три входных
числа через `setLong` и вызовите `registerOutParameter(4, Types.VARCHAR)`.
После `execute()` прочтите статус через `getString(4)`.

Для (101, 1, 5) соединение A получает «очередь» и видит заявку на пять
единиц в зоне «юг». Заявка сохраняет количество и зону на момент проверки.
Товар не резервируется, наличие при сборке не гарантируется. Откат к точке
после 101 удаляет более позднюю заявку 108. Повтор 101 на том же операторе
даёт DUPLICATE_KEY, чтение прежнего OUT — HY010. Свежий SELECT в B видит
101 только после `a.commit()`. Закрытие B без фиксации отменяет заявку 109.
После `--open-typed DIR` с теми же флагами тест проверяет очередь и остатки
без повторного DDL, повторяет 109 и явно вызывает `rollback()`.

### Повторная подача заявки

[PickRetryServerTest на Java 17](src/test/java/org/altoradb/jdbc/PickRetryServerTest.java)
использует отдельную базу и [параметры запуска для регистрации заявки](#регистрация-заявки-на-отбор).
В обоих соединениях выберите v12 и вызовите `setAutoCommit(false)`.
Маска v12 остаётся 4095. Флаг `--allow-package-insert` нужен даже для повтора
без вставки. Вызов без разрешения возвращает `PACKAGE_INSERT_DISABLED`.

До первой точки сохранения тест публикует тело с опечаткой `v_misssing` в
обработчике, сверяет SQLWarning 01000 с USER_ERRORS и исправляет тело.
Проверьте параметры обеих процедур в USER_ARGUMENTS. Для
`begin altora.pick_api.submit_once(?, ?, ?, ?); end;` задайте номер заявки,
товар и количество через `setLong`, затем `registerOutParameter(4, Types.VARCHAR)`.
Считывайте `getString(4)` только после успешного `execute()`.

| Вызов в A на одном CallableStatement | Результат | Что видит A |
| --- | --- | --- |
| (101, 1, 5), затем точка сохранения | очередь | 101 в зоне «юг» |
| (101, 1, 5) | повтор | та же 101 |
| (102, 2, 8) | очередь | 101 и 102 |
| Откат к точке | — | только 101 |
| (101, 1, 4) или (101, 2, 5) | DUPLICATE_KEY | только 101, чтение прежнего OUT даёт HY010 |
| (101, 1, 5) после каждой ошибки | повтор | та же 101 |

У прежнего `submit` совпадение всех полей при доступном товаре по-прежнему
даёт DUPLICATE_KEY. Вызов с ошибкой сохраняет прежнюю работу клиента.
Внутри процедуры [обработчик дубликата](../../server/core/packages.md#границы-отката-при-повторной-подаче)
может завершиться успешно и оставить более ранние изменения того же вызова.
Например, если сначала вставить 109, а затем обработать конфликт 101,
вставка 109 останется до решения клиента. Если передать ошибку наружу
через `RAISE;`, вставка 109 откатится вместе с вызовом.

Свежий SELECT в B видит пустую очередь до `a.commit()` и только 101 после него.
В B тест меняет зону и исчерпывает остаток. Повтор 101 сохраняет «юг»,
для нового номера с теми же товаром и количеством ответ — «мало».
После отката изменений склада B подаёт 102 и закрывается без COMMIT.
При `--open-typed DIR` с прежними флагами тест без повторного DDL получает
«повтор» для 101 и «очередь» для 102, затем явно откатывает 102.

**Повтор ограничен сроком жизни неизменной строки.** Заявка не резервирует
товар. После удаления, изменения или повторной выдачи номера нельзя
восстановить историю по текущей строке. При потере ответа проверьте
состояние отдельным подключением и не отправляйте запись автоматически.

### Резерв товара

[Сквозной тест Java 17](src/test/java/org/altoradb/jdbc/StockReserveServerTest.java)
использует отдельные таблицы `altora.stock_balance` с первичным ключом товара
и `altora.stock_hold` с первичным ключом резерва. Для изолированного стенда
запустите `altorad --port 0 --create-typed DIR --allow-package-ddl --package-dictionary --allow-package-insert --allow-package-update`.
Разрешения INSERT и UPDATE независимы. Они действуют для всех локальных
клиентов v12. Словарь нужен для сверки исходного текста, ошибок и параметров.

**Перед вызовами задайте `setAutoCommit(false)` в обоих соединениях v12.**
Сервер не получает этот параметр и не может проверить режим JDBC.
Даже при `autoCommit=true` вызов через CallableStatement не отправит COMMIT.
Обе записи могут остаться в транзакции до следующего DML с автофиксацией,
неявной фиксации перед DDL или завершения транзакции клиентом.

Опечатка `v_oldd` в WHERE даёт SQLWarning с SQLState 01000. Сверьте
UNKNOWN_NAME и позицию в USER_ERRORS, исправьте тело и проверьте шесть
позиций в USER_ARGUMENTS. Для `begin altora.reserve_api.place(?, ?, ?, ?, ?, ?); end;`
передайте номер резерва, товар и количество через `setLong` в позициях 1–3.
Зарегистрируйте OUT в позициях 4 и 5 как `Types.NUMERIC`, в позиции 6
как `Types.VARCHAR`. Читайте результаты после `execute()` через `getLong(4)`,
`getLong(5)` и `getString(6)`. Проверяйте `wasNull()` сразу после чтения
остатка, чтобы отличить ноль от NULL.

| Результат | Число строк (4) | Свободно (5) | Статус (6) |
|---|---|---|---|
| Резерв 201 на три из семи единиц товара 1 | 1 | 4 | резерв |
| Резерв на оставшиеся четыре | 1 | 0 | резерв |
| После чтения строка исчезла или сравнение в WHERE не прошло | 0 | NULL | повтор |
| При новом вызове доступно меньше запрошенного | 0 | NULL | мало |

Процедура копирует `SQL%ROWCOUNT` сразу после [условного UPDATE](../../server/core/packages.md#условное-изменение-строки).
При нуле вставки нет. Решение о повторе принимает клиент. После ожидания
блокировки ядро сравнивает текущие значения количества, резерва и зоны
с прочитанными. Изменение с последующим возвратом к прежнему значению
не нарушает равенства.

Тест откатывает второй резерв к точке после 201. Повтор номера 201 даёт
DUPLICATE_KEY и отменяет увеличение `held` этого вызова. Все три прежних OUT
становятся недоступны с SQLState HY010. Свежие запросы в B видят `held = 3`
и единственный резерв 201 после `a.commit()`. Закрытие B без фиксации
отменяет резерв 203 на четыре единицы. При `--open-typed DIR` с теми же
флагами тест сверяет обе таблицы без повторного DDL, снова создаёт 203
и явно отменяет его через `rollback()`.

### Снятие резерва

[Сквозной тест Java 17](src/test/java/org/altoradb/jdbc/StockReleaseServerTest.java)
создаёт отдельную базу и публикует обе процедуры `altora.reserve_api`.
На изолированном стенде с синтетическими данными запустите
`altorad --port 0 --create-typed DIR --allow-package-ddl --package-dictionary --allow-package-insert --allow-package-update --allow-package-delete`.
Словарь нужен для диагностики, INSERT и UPDATE для `place`, UPDATE и DELETE
для `release_hold`. Разрешения действуют для всех локальных клиентов v12
до остановки сервера.

**Задайте `setAutoCommit(false)` в обоих соединениях v12.**
После вызова явно выполните `commit()` или `rollback()`. Сервер не получает
режим JDBC. Вызов пакета сам не фиксирует изменения. Закончите исправление
пакета до начала рабочих транзакций, поскольку DDL может зафиксировать
предыдущие изменения.

При опечатке `v_needd` в DELETE тест сверяет предупреждение SQLState 01000
с UNKNOWN_NAME и позицией в USER_ERRORS. После исправления он проверяет
исходный текст и сигнатуры по USER_SOURCE и USER_ARGUMENTS.
Для `begin altora.reserve_api.release_hold(?, ?, ?, ?, ?); end;`
передайте через `setLong` номер резерва и товар в позиции 1 и 2.
Зарегистрируйте OUT в позициях 3 и 4 как `Types.NUMERIC`, в позиции 5
как `Types.VARCHAR`. После `execute()` вызовите `getLong(3)`, `getLong(4)`,
сразу проверьте `wasNull()`, затем прочитайте `getString(5)`.

| Ситуация | Снято (3) | Свободно (4) | Статус (5) |
|---|---|---|---|
| Снят резерв 201 на три единицы из пяти занятых при общем количестве семь | 1 | 5 | снято |
| При начальном чтении нет резерва с этим номером | 0 | NULL | нет |
| Условия UPDATE не выполнены, DELETE пропущен | 0 | NULL | повтор |
| Номер резерва или товара пустой либо неположительный | 0 | NULL | ввод |
| Товар не найден, резерв чужой или количества противоречат друг другу | 0 | NULL | сверка |

При «повтор» перечитайте данные. Устойчивое несовпадение зоны требует
сверки. При успешном UPDATE и нулевом результате
[условного DELETE](../../server/core/packages.md#условное-удаление-строки)
процедура поднимает `NO_DATA_FOUND` за пределами обработчиков начальных
чтений. Ошибка выходит из вызова и откатывает его UPDATE. Попытка прочесть
прежние OUT даёт SQLState HY010. Не выдавайте повторно номера удалённых
заявок. Запоздалое снятие может затронуть новый резерв с тем же номером и товаром.

В тесте A фиксирует резервы 201 и 202 на три и две единицы и ставит точку.
Пока A снимает 201, свежие запросы B видят обе заявки и `held = 5`.
A откатывает снятие к точке, выполняет его ещё раз и фиксирует результат.
В B остаётся 202 при `held = 2`, повтор 201 даёт «нет». Закрытие B без
фиксации отменяет снятие 202. После `--open-typed DIR` с теми же флагами
тест сверяет сохранённое тело и обе таблицы без повторного DDL, снимает
202 с результатом (1, 7, «снято») и явно откатывает изменение.

### Выбор версии для одного подключения

По умолчанию или со свойством `protocolVersion=6` драйвер запрашивает v6. Для точных чисел и дат в SELECT из DUAL передайте строку `"7"` через Properties. URL остаётся прежним. Версию нельзя изменить в открытом соединении. Если сервер отказал, драйвер передаёт ошибку приложению без повторного подключения. На обычном сервере клиенты v6 и v7 могут работать одновременно.

```java
String url = "jdbc:altoradb://127.0.0.1:" + port;
var options = new java.util.Properties();
options.setProperty("protocolVersion", "7");
try (var c = java.sql.DriverManager.getConnection(url, options);
     var p = c.prepareStatement("select cast(-12.305 as number(5,2)) as n, "
             + "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') as d from dual");
     var rows = p.executeQuery()) {
    if (!rows.next()) throw new AssertionError();
    var number = rows.getBigDecimal("N"); // -12.31
    var date = rows.getObject("D", java.time.LocalDateTime.class); // 2024-02-29T23:59:59
}
```

* Для `CAST(... AS NUMBER(p,s))` метаданные сообщают NUMERIC, точность и масштаб. `getBigDecimal` сохраняет масштаб, `getString` возвращает десятичную запись без экспоненты. Дробное значение при чтении целым или выход за границы целевого типа дают SQLState 22003. Значение можно перечитать.
* Для `TO_DATE` с маской из примера имя типа DATE, тип JDBC TIMESTAMP, точность 19. Через `getObject` доступен LocalDateTime без пересчёта часового пояса, через `getString` — дата и время до секунды, включая полночь. Календарные перегрузки и `getTimestamp` пока недоступны.
* `CAST(NULL AS NUMBER(5,2))` и `CAST(NULL AS DATE)` сохраняют метаданные типа. После геттера проверяйте `wasNull()`. Драйвер проверяет всю полученную порцию до выдачи её первой строки. При повреждении ответа он закрывает соединение с SQLState 08006.

### Публичная функция пакета в v12

Функция `warehouse.free_qty` читает количество товара и резерв в текущей
транзакции. Для семи единиц с резервом две она вернёт пять. Нулевой
остаток отличается от NULL, который означает, что посчитать остаток нельзя.

Запустите отдельную пустую базу в памяти. Пример создаёт собственную
`altora.stock` и читает словарь. Для вызова без чтения словаря достаточно
`--allow-package-ddl`. На диске публикация публичной функции отклоняется
с `UNSUPPORTED_JOURNAL_METADATA` до предварительной фиксации.

```sh
cargo run --locked --manifest-path server/altorad/Cargo.toml -- --port 0 --typed-memory --allow-package-ddl --package-dictionary
```

Подставьте в `port` число из READY. Передайте две части пакета по отдельности.
В словаре результат имеет позицию 0. В JDBC параметры нумеруются с единицы,
поэтому зарегистрируйте OUT на месте первого `?` и передайте ключ на месте второго.

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "12");
String url = "jdbc:altoradb://127.0.0.1:" + port;
try (var c = java.sql.DriverManager.getConnection(url, options);
     var s = c.createStatement()) {
    c.setAutoCommit(false);
    s.execute("create table altora.stock(id number not null, qty number, held number, zone varchar2(16))");
    s.executeUpdate("insert into altora.stock values (1,7,2,'юг')");
    s.executeUpdate("insert into altora.stock values (2,8,8,'север')");
    s.executeUpdate("insert into altora.stock values (3,null,0,'юг')");
    c.commit();
    s.execute("create package altora.warehouse as "
            + "function free_qty(p_id in number) return number; end warehouse;");
    if (s.getWarnings() != null) throw s.getWarnings();
    s.execute("""
            create package body altora.warehouse as
              function free_qty(p_id in number) return number as
                q number;
                h number;
              begin
                if p_id is null or p_id <= 0 then return null; end if;
                select qty, held into q, h from altora.stock where id = p_id;
                if q is null or h is null or q < 0 or h < 0 or h > q then return null; end if;
                return q - h;
              exception when no_data_found then return null;
              end free_qty;
            end warehouse;""");
    if (s.getWarnings() != null) throw s.getWarnings();
    try (var rows = s.executeQuery("select * from user_arguments where object_name='FREE_QTY' order by position")) {
        if (!rows.next() || !"RETURN".equals(rows.getString(4)) || rows.getLong(5) != 0
                || rows.wasNull() || !"OUT".equals(rows.getString(6))) throw new AssertionError();
        if (!rows.next() || !"P_ID".equals(rows.getString(4)) || rows.getLong(5) != 1
                || !"IN".equals(rows.getString(6)) || rows.next()) throw new AssertionError();
    }
    try (var call = c.prepareCall("begin ? := altora.warehouse.free_qty(?); end;")) {
        call.registerOutParameter(1, java.sql.Types.NUMERIC);
        call.setLong(2, 1);
        call.execute();
        if (call.getLong(1) != 5 || call.wasNull()) throw new AssertionError();
        call.setLong(2, 2);
        call.execute();
        if (call.getLong(1) != 0 || call.wasNull()) throw new AssertionError();
        call.setLong(2, 3);
        call.execute();
        if (call.getLong(1) != 0 || !call.wasNull()) throw new AssertionError();
        call.setNull(2, java.sql.Types.NUMERIC);
        call.execute();
        if (call.getLong(1) != 0 || !call.wasNull()) throw new AssertionError();
    }
}
```

При двух строках с одним положительным ключом вызов вернёт ошибку
`TOO_MANY_ROWS`. После исправления данных повторите вызов на том же плане.
После замены тела старый план даст `STALE_PACKAGE`. В этом случае закройте
его и заново вызовите `prepareCall`. Обе ошибки сбрасывают прежний результат.
Попытка прочитать его через `getLong(1)` даст SQLState HY010.

[Проверка на двух соединениях](src/test/java/org/altoradb/jdbc/WarehouseFunctionServerTest.java)
также устанавливает в пакет процедуру `read_qty`, проверяет предупреждение
01000 и координаты в USER_ERRORS, видимость UPDATE до и после COMMIT
и ROLLBACK и результат 4294967296.

### Точные числа и даты в таблицах

Запустите отдельный процесс [altorad для типизированной базы](../../server/altorad/README.md#протокол-версии-8). Временная база запускается с `--typed-memory`. Для дисковой базы добавьте после номера порта `--create-typed DIR` при создании и `--open-typed DIR` при следующем запуске. Передайте через Properties строковое свойство `protocolVersion` со значением `8`, `9`, `10` или `11`. Согласование H проверяет версию и всю маску (127 для v8, 255 для v9, 511 для v10, 511 с запрошенными расширениями для v11). Клиенты этих версий могут работать с одной базой одновременно. Без свойства или с v6 и v7 сервер вернёт `BAD_VERSION`. Обычные базы в памяти и на диске возвращают `BAD_VERSION` при выборе v8–v11. В режиме `--typed-memory` остановка процесса удаляет данные даже после COMMIT.

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "8");
try (var c = java.sql.DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
     var s = c.createStatement()) {
    s.execute("create table app.ledger(id number primary key, amount number(5,2), d date)");
    s.execute("insert into app.ledger values (1, cast(-12.305 as number(5,2)), "
            + "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))");
    try (var rows = s.executeQuery("select amount, d from app.ledger")) {
        if (!rows.next()) throw new AssertionError();
        var amount = rows.getBigDecimal("AMOUNT"); // -12.31
        boolean missing = rows.wasNull();
        var date = rows.getObject("D", java.time.LocalDateTime.class);
    }
}
```

В версиях v8–v11 для записи точных значений можно использовать константы SQL с `CAST`, `TO_DATE` или `NULL`. В v6–v8 входные привязки E ограничены NULL, целым i64 и текстом. [Сквозной тест](src/test/java/org/altoradb/jdbc/V8ServerTest.java) проверяет словарь пустой таблицы, видимость записи до и после COMMIT и повторную выборку с `fetchSize=1` во втором соединении.

### Запись DATE в v9–v11

Для записи в столбец DATE в `INSERT … VALUES` или `UPDATE … SET` выберите [протокол v9](../../server/altorad/README.md#протокол-версии-9), v10 или v11. В примере используется таблица из предыдущего раздела. Передайте `java.time.LocalDateTime` через `setObject(i, date)` или `setObject(i, date, java.sql.Types.TIMESTAMP)`. Для NULL доступны `setNull(i, java.sql.Types.TIMESTAMP)` и `setObject(i, null, java.sql.Types.TIMESTAMP)`.

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "9");
try (var c = java.sql.DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
     var change = c.prepareStatement("update app.ledger set d = ? where id = ?")) {
    change.setObject(1, java.time.LocalDateTime.of(2024, 2, 29, 12, 34, 56));
    change.setInt(2, 1);
    change.executeUpdate();
    change.setNull(1, java.sql.Types.TIMESTAMP);
    change.executeUpdate();
}
```

Драйвер передаёт поля календаря без преобразования часового пояса. Допустимы годы 1–9999 и целые секунды. При выходе за диапазон или ненулевых наносекундах `setObject` выдаёт SQLDataException с SQLState 22007 до отправки запроса. Прежняя привязка сохраняется. Значения с часовым поясом или смещением, `java.sql.Timestamp` и метод `setTimestamp` не поддерживаются. В v6–v9 дробные числа передавать параметром нельзя.

В v9, v10 и v11 без расширения DATE драйвер отклоняет привязку даты к SELECT и DELETE локально. В этих режимах сервер возвращает `TYPE_MISMATCH` при подготовке сравнения столбца DATE с параметром и при передаче даты в условие UPDATE по столбцу другого типа. Для чтения используйте `getObject(i, java.time.LocalDateTime.class)` и `wasNull()`. [Тест с подставным сервером](src/test/java/org/altoradb/jdbc/V9PeerTest.java) сверяет кадры и отсутствие отправки после локальных ошибок. [Тест с altorad](src/test/java/org/altoradb/jdbc/V9ServerTest.java) проверяет повторное выполнение и видимость из второй сессии.

### Параметр NUMBER в v10 и v11

Для записи в `NUMBER(p,s)` задайте свойство `protocolVersion` равным `10` или `11` до подключения к типизированной базе. Передайте `BigDecimal` через `setBigDecimal(i, n)`, `setObject(i, n)` или `setObject(i, n, Types.NUMERIC)`. Допустимы также `Types.DECIMAL`, `JDBCType.NUMERIC` и `JDBCType.DECIMAL`. Для NULL используйте `setNull(i, Types.NUMERIC)` или `setObject(i, null, Types.DECIMAL)`. Драйвер сохраняет только успешную привязку. Сменить масштаб можно на том же плане. Перегрузка с отдельным аргументом масштаба и числа с плавающей точкой не поддерживаются.

* В кадре E за тегом 5 идут знаковый коэффициент i128 LE и исходный масштаб i32 LE. Коэффициент `unscaledValue()` вместе с конечными нулями должен укладываться в 38 десятичных цифр. Иначе драйвер выдаёт SQLDataException с SQLState 22003 до отправки и сохраняет прежнюю привязку. Масштаб допускает весь диапазон int. Драйвер передаёт обе части без пересчёта и округления. Сервер округляет к масштабу столбца один раз, половины от нуля, и проверяет точность. При чтении `getBigDecimal` сохраняет масштаб столбца.
* Целые методы `setInt` и `setLong`, а также явные целые типы в `setObject` передают i64 для обычного NUMBER. Для записи в точный столбец передавайте даже целое значение как `BigDecimal` без указания целого типа. Для обычного NUMBER, включая ключ и границу отбора, сервер проверяет, что переданный через тег 5 параметр точно представим как i64. При дробной части или выходе за границы выполнение завершается с `NUMERIC_OVERFLOW`. Для сравнения по столбцу `NUMBER(p,s)` с параметром нужно расширение v11. Блоки недоступны.
* [PeerTest v10](src/test/java/org/altoradb/jdbc/V10PeerTest.java) проверяет байты, крайние масштабы и совместимость старых версий. [ServerTest v10](src/test/java/org/altoradb/jdbc/V10ServerTest.java) проверяет разные масштабы, точность ключа, совместную запись с DATE, метаданные, повтор, снимок и откат.

### Расширения v11

При выборе [версии 11](../../server/altorad/README.md#протокол-версии-11) задайте в Properties строку `protocolExtensions`. Если её пропустить, драйвер запросит только DATE, как в предыдущем выпуске. Допустимы ровно четыре строки. При другой версии, включая версию по умолчанию, любое указание этого свойства вызывает `SQLFeatureNotSupportedException` до открытия соединения.

| protocolExtensions | Сравнение с параметром | Маска ответа |
|---|---|---|
| `"0"` | Без расширений | 511 |
| `"512"` | DATE | 1023 |
| `"1024"` | NUMBER(p,s) | 1535 |
| `"1536"` | DATE и NUMBER(p,s) | 2047 |

Драйвер передаёт маску запроса после `H` и байта версии в формате u32 LE. Для успеха нужен ответ длиной 32 байта со статусом 0, версией 11 и точной маской `511 | запрос`. Если сервер отказал или вернул другую маску, драйвер завершает подключение с ошибкой без повторной попытки. Маска действует на одном соединении. При отключённом расширении сервер отклоняет подготовку соответствующего фильтра с `TYPE_MISMATCH`. Привязки для записи DATE и NUMBER(p,s) доступны при любой маске v11.

### Сравнение NUMBER(p,s) с параметром в v11

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "11");
options.setProperty("protocolExtensions", "1024");
```

В SELECT, UPDATE и DELETE справа от сравнения столбца NUMBER(p,s) укажите `?`. Допустимы `=`, `<>`, `<`, `<=`, `>` и `>=`. Передайте `BigDecimal` тем же способом, что при записи. Можно также использовать `setInt` или `setLong` для целого порога. При NULL с любой стороны ни одно сравнение не даёт совпадения.

Сервер сравнивает с исходным числом без округления до масштаба столбца. Например, при масштабе 2 порог `1.249` меньше хранимого `1.25`, хотя при записи округлился бы до `1.25`. Порог за пределами диапазона столбца допустим. На том же плане можно менять масштаб, включая отрицательный, и исправлять привязку после `TYPE_MISMATCH`.

### Сравнение DATE с параметром в v11

В SELECT, UPDATE и DELETE справа от сравнения столбца DATE укажите `?`. Поддерживаются `=`, `<>`, `<`, `<=`, `>` и `>=`. Передайте `LocalDateTime` с точностью до секунды тем же способом, что при записи. Если столбец или параметр равен NULL, сравнение не даёт совпадения. При передаче числа или непустой строки сервер вернёт `TYPE_MISMATCH`. Исправьте привязку и выполните тот же оператор повторно.

```java
var options = new java.util.Properties();
options.setProperty("protocolVersion", "11");
try (var c = java.sql.DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
     var query = c.prepareStatement("select id from app.ledger where d >= ? order by id")) {
    query.setObject(1, java.time.LocalDateTime.of(2024, 2, 29, 23, 59, 59));
    try (var rows = query.executeQuery()) {
        while (rows.next()) {
            long id = rows.getLong(1);
        }
    }
    query.setNull(1, java.sql.Types.TIMESTAMP);
    try (var rows = query.executeQuery()) {
        if (rows.next()) throw new AssertionError();
    }
}
```

[PeerTest v11](src/test/java/org/altoradb/jdbc/V11PeerTest.java) проверяет все четыре маски, байты даты и числа, сохранение прежней привязки при локальной ошибке. [ServerTest v11](src/test/java/org/altoradb/jdbc/V11ServerTest.java) проверяет шесть сравнений на границе суток и при дробном пороге, повтор после ошибки, запись DATE и NUMBER, удаление, откат и совместимость с v8–v10.

### Таблица и транзакция

Пример для пустой одноразовой базы, в котором `port` уже задан, а классы импортированы из `java.sql`.

```java
String url = "jdbc:altoradb://127.0.0.1:" + port;
try (Connection c = DriverManager.getConnection(url);
     Statement s = c.createStatement()) {
    c.setAutoCommit(false);
    s.executeUpdate("create table app.sample(id number primary key, label varchar2(8))");
    try (PreparedStatement p = c.prepareStatement("insert into app.sample values (?,?)")) {
        p.setInt(1, 1);
        p.setString(2, "ёж");
        p.executeUpdate();
    }
    c.commit();
    s.setFetchSize(1);
    try (ResultSet rows = s.executeQuery("select * from app.sample order by id")) {
        while (rows.next()) {
            String label = rows.getString("LABEL");
            boolean missing = rows.wasNull();
        }
    }
    s.executeUpdate("drop table app.sample");
}
```

## Поддерживаемые операции

- По умолчанию после успешной команды DML через Statement или PreparedStatement драйвер отправляет COMMIT. Для [регистрации заявки](#регистрация-заявки-на-отбор) и [резерва товара](#резерв-товара) используйте ручную фиксацию. Если сервер отклонил автоматический COMMIT, драйвер откатывает запись до следующего запроса. Если откат не подтверждён, драйвер закрывает соединение. Приложение получает исходную ошибку COMMIT, а ошибки отката и закрытия доступны через `getSuppressed()`. При потере ответа на COMMIT соединение закрывается без повтора записи. При переходе с ручной фиксации на автоматическую драйвер также отправляет COMMIT. При отказе этого перехода сохраняется ручной режим. В ручном режиме доступны `commit()`, `rollback()`, `setSavepoint()`, `setSavepoint(name)` и `rollback(point)`. SQL-команды меняют ту же транзакцию. Сессия читает собственные изменения и зафиксированные чужие данные (READ COMMITTED). Закрытие соединения откатывает незавершённую работу.
- Для CREATE TABLE, DROP TABLE и команд транзакций подготовка локальная. Сервер получает команду только при выполнении. Ошибка разбора DDL сохраняет транзакцию. После разбора сервер сначала фиксирует прошлые записи, затем проверяет каталог. Даже TABLE_EXISTS может означать, что предыдущая запись уже видна другой сессии. Ошибка самой неявной фиксации может сохранить точки отката. После ошибки DDL драйвер проверяет точку при откате на сервере. Ответ NO_SAVEPOINT делает эту ссылку недействительной. Повторное задание имени через SQL или JDBC заменяет прежнюю точку.
- Statement выполняет SQL без параметров. В PreparedStatement до 32 знаков `?` вне кавычек и комментариев `--` и `/* … */` заменяются на `:P1`, `:P2` и далее. Индексы начинаются с 1. Привязки сохраняются до замены или `clearParameters()`. Для целого NUMBER в диапазоне i64 используйте `setInt`, `setLong` или `setBigDecimal` без дробной части. Для VARCHAR2 используйте `setString` с текстом до 4000 байт UTF-8 без NUL. Пустая строка означает NULL. Явный NULL можно передать через `setNull`. Поддерживается `setObject` для тех же значений. При указании целевого типа TINYINT, SMALLINT, INTEGER или BIGINT драйвер проверяет диапазон знакового целого на 8, 16, 32 или 64 бита соответственно. Переполнение или дробная часть приводят к SQLDataException с SQLState 22003 при привязке до отправки запроса.
- Для SELECT доступны `executeQuery()` либо `execute()` с `getResultSet()`. Для числа изменённых строк используйте `executeUpdate()` или `executeLargeUpdate()`. При превышении диапазона int или long драйвер выдаёт SQLDataException с SQLState 22003. Запись уже могла быть зафиксирована. После переполнения int доступен `getLargeUpdateCount()` без повторного исполнения.
- ResultSet доступен для чтения вперёд. `setFetchSize` принимает 1–1024, 0 возвращает стандартный размер 64. Драйвер уменьшает порцию для широких строк, чтобы уложиться в 1 МиБ. После конца выборки `next()` возвращает false. Геттеры принимают номер или имя колонки. `getObject` возвращает BigDecimal, String, LocalDateTime для DATE либо null. После числового геттера различайте ноль и NULL через `wasNull()`.
- Для двух одновременных выборок создайте два оператора. Повторное исполнение закрывает прежний ResultSet своего оператора. COMMIT и ROLLBACK сохраняют открытые курсоры. Закрытие оператора закрывает и выборку, закрытие соединения освобождает все его ресурсы. Повторный `close()` безопасен. Для отмены вызовите `Statement.cancel()` из другого потока. Ожидайте итог исходного выполнения. При CANCELLED предыдущая работа транзакции сохраняется.
- JDBC реализован частично. Для неподдерживаемых операций, включая именованные привязки, произвольные блоки, групповое выполнение команд через executeBatch, получение сгенерированных ключей, обновление через ResultSet, `releaseSavepoint` и `DatabaseMetaData.getIndexInfo()`, драйвер выдаёт SQLFeatureNotSupportedException. Для `setClientInfo` интерфейс требует SQLClientInfoException.

## Просмотр словаря

`Connection.getMetaData()` возвращает сведения о драйвере, сервере, URL и возможностях соединения. Целевой интерфейс — JDBC 4.3 из Java 17. Полная совместимость не заявлена. Версию сервера драйвер получает из `SYS.V$VERSION`, имя пользователя из `SYS.DUAL`. Уровень изоляции — READ COMMITTED, выборки читаются только вперёд, курсоры сохраняются после COMMIT и ROLLBACK.

В TCP v6–v12 сервер открывает сессию через [open_session()](../../server/core/select-tables.md#поддерживаемые-запросы). Схема для имён без префикса всегда ALTORA. `Connection.getSchema()` возвращает её даже при пустом каталоге и при работе с таблицами APP. Смена схемы через `setSchema()` недоступна.

[DatabaseMetaData.getTypeInfo()](https://docs.oracle.com/en/java/javase/17/docs/api/java.sql/java/sql/DatabaseMetaData.html#getTypeInfo()) возвращает локальный снимок из 18 столбцов в порядке DATA_TYPE. В v6 и v7 две строки, в v8–v11 три. Вызовы `getSchema()` и `getTypeInfo()` не отправляют SQL и не меняют транзакцию.

| Тип | JDBC | Параметры и ограничения |
|---|---|---|
| NUMBER | NUMERIC | Основание 10. В v6 и v7 точность 19, масштаб 0, CREATE_PARAMS содержит NULL. В v8–v11 точность до 38, масштаб от 0 до 38, CREATE_PARAMS равен `precision,scale`. NUMBER без параметров во всех версиях хранит целое i64 |
| VARCHAR2(n) | VARCHAR | CREATE_PARAMS содержит `length`. Обязательная длина от 1 до 4000 байт UTF-8. PRECISION равна 4000 для однобайтовых символов. Литерал ограничен одинарными кавычками, регистр учитывается. Масштаб и основание содержат NULL |
| DATE (v8–v11) | TIMESTAMP | Точность 19, время до секунды. Параметры создания, границы масштаба и основание содержат NULL |

Все типы допускают NULL и поддерживают сравнения в WHERE без LIKE (`typePredBasic`). Автонумерации нет. Логические признаки можно читать через `getBoolean()`. BOOLEAN используется только в метаданных.

Для просмотра объектов вызовы [DatabaseMetaData](https://docs.oracle.com/en/java/javase/17/docs/api/java.sql/java/sql/DatabaseMetaData.html) используют [представления ALT-54](../../server/core/dictionary.md) в том же соединении. Сервер выбирает видимые объекты. Пользователь TCP всегда ALTORA. Различие между доступом к данным и доступом к метаданным для двух пользователей проверяется в ядре. Драйвер не моделирует выдачу прав.

| Метод | Источник и результат |
|---|---|
| `getSchemas()`, `getSchemas(catalog, schemaPattern)` | Уникальные значения OWNER из ALL_TABLES по алфавиту. Схемы без видимых таблиц не попадают в результат |
| `getTables(catalog, schemaPattern, tablePattern, types)` | ALL_TABLES по схеме и имени. Единственный тип TABLE также доступен через `getTableTypes()`. При types = null фильтра нет, пустой массив и список без TABLE дают пустой результат |
| `getColumns(catalog, schemaPattern, tablePattern, columnPattern)` | ALL_TAB_COLUMNS по схеме, таблице и позиции COLUMN_ID с единицы. Для NUMBER возвращается NUMERIC с точностью 19, масштабом 0 и основанием 10. Для NUMBER(p,s) значения COLUMN_SIZE и DECIMAL_DIGITS равны p и s, для DATE — 19 и 0. Для VARCHAR2 возвращается VARCHAR. CHAR_OCTET_LENGTH задаёт предел в байтах UTF-8. COLUMN_SIZE равен максимальному числу однобайтовых символов. Многобайтовых символов поместится меньше |
| `getPrimaryKeys(catalog, schema, table)` | Только строки ALL_TAB_COLUMNS с PRIMARY_KEY = Y, по имени столбца. Ключ одноколоночный, KEY_SEQ равен 1. Имя ограничения неизвестно, PK_NAME содержит NULL |

В v8–v11 драйвер запрашивает десять полей [словаря](../../server/core/dictionary.md#точные-типы) одним запросом. У NUMBER без параметров DATA_PRECISION и DATA_SCALE равны NULL, у NUMBER(19,0) равны 19 и 0. Результаты `getColumns()` у этих типов совпадают. Для восстановления объявления используйте прямой SELECT из ALL_TAB_COLUMNS. Неполная пара, нарушение условий 1 ≤ p ≤ 38 и 0 ≤ s ≤ p или несовместимые с типом поля приводят к ошибке чтения всего снимка.

Каталогов нет. `getCatalogs()` пуст, в фильтре каталога допустимы null и пустая строка. Непустое имя каталога не совпадает ни с одним объектом. Сравнение имён учитывает регистр словаря, верхний для имён ALT-54. В шаблонах null снимает ограничение, пустая строка не совпадает с именем, `%` заменяет любую последовательность, `_` заменяет один символ. Для буквального подчёркивания используйте `getSearchStringEscape()`, который возвращает обратную косую черту. Для `getPrimaryKeys` укажите точное имя таблицы, в том числе символы `_` без экранирования. Схема null разрешает все видимые схемы, пустая строка не совпадает ни с одной.

```java
DatabaseMetaData md = c.getMetaData();
String name = "ORDER" + md.getSearchStringEscape() + "_ITEM";
try (ResultSet columns = md.getColumns(null, "APP", name, "%")) {
    while (columns.next()) {
        String column = columns.getString("COLUMN_NAME");
        int type = columns.getInt("DATA_TYPE");
    }
}
```

Драйвер считывает один снимок за вызов, закрывает служебный курсор и план, затем отдаёт локальный результат с `getStatement() == null`. Фильтрация выполняется в драйвере. Полная выборка словаря должна укладываться в общий лимит результатов сервера 2 МиБ на сессию и в 65 536 строк на вызов драйвера. При превышении лимита вызов завершается ошибкой. Повторите вызов после DDL, чтобы получить новое описание. Старый результат сохраняется до его закрытия или закрытия соединения. У локальных результатов `getObject()` возвращает String, Integer, Short, Boolean либо null. Неиспользуемые поля содержат NULL. Проверяйте `wasNull()` после числовых геттеров. Запросы сведений об индексах, внешних ключах и правах пока дают SQLFeatureNotSupportedException.

## Сверка с автономным OCI x86

[JdbcTest](src/test/java/org/altoradb/jdbc/JdbcTest.java) через DriverManager повторяет обе части [сценария T-007](../../tools/oci-diagnostics/table-scenario.h) из ALT-43. Сравниваются утверждения двух тестов на одинаковых синтетических данных. Цель `integration` выполняет JDBC на Linux. Независимый прогон DLL с CP1251 и UTF-16LE входит в [проверку OCI](../../tools/oci-diagnostics/SQL.md) через `make check-sql` в корне проекта.

| Проверка | Ожидаемый результат для обоих клиентов |
|---|---|
| Два соединения A и B с ручной фиксацией | A читает новые значения, B выполняет свежий запрос до и после каждой из семи фиксаций A |
| Три вставки, два UPDATE, два DELETE | Счётчики 1, 1, 1, 0, 2, 1, 0. При DUPLICATE_KEY обе строки сохраняются. В конце остаются (1, «y», 7) и (3, «x», 8) |
| Пересоздание APP.T | Между DROP и CREATE новая подготовка даёт NO_TABLE. Старые SELECT и три плана DML дают STALE_TABLE. Отдельный курсор дочитывает ID 3 и конец. Новый план видит пустую таблицу |
| Снимки | Старый курсор читает прежнее значение после COMMIT и после отката. Проверяются откат к точке, полный откат, SYNTAX и фиксация до TABLE_EXISTS |
| Описание плана | ID и GRP имеют тип NUMBER (JDBC NUMERIC, точность 19, масштаб 0). LABEL имеет тип VARCHAR2 (JDBC VARCHAR), ширина меняется с 8 до 16 байт UTF-8. Размер буфера OCI в UTF-16LE равен 16 и 32 байтам соответственно |

Для второго LABEL индикатор OCI равен −1, в JDBC проверяется `wasNull()` сразу после чтения. Концу выборки OCI_NO_DATA соответствует `next() == false`. В ResultSetMetaData имена и типы получены из P. Исходная таблица и схема неизвестны, для допуска NULL возвращается `columnNullableUnknown`.

## Контракт сессии

`org.altoradb.jdbc.V6Session(port, timeoutMillis)` принимает порт из строки READY и положительный тайм-аут подключения и чтения в миллисекундах. Согласование H требует версию 6 и маску 31. Сервер выдаёт номер сессии, порт управления и 16 байт секрета. В основном канале одновременно ожидается один ответ. Все команды после H получают возрастающий номер. Длина тела кадра ограничена диапазоном 1–1 048 576 байт.

1. `prepare(sql)` отправляет P и возвращает план. `kind()` различает SELECT, INSERT, UPDATE и DELETE. В `columns()` ширина 0 означает NUMBER, 1–4000 означает предел VARCHAR2 в байтах UTF-8. Для блока DBMS_OUTPUT сессия освобождает план и выдаёт SQLFeatureNotSupportedException.
2. `execute(plan, args)` передаёт в E до 32 привязок в порядке `parameters()`. Допустимы Long, String и null. Пустая строка означает NULL. Результат SELECT представлен Cursor, результат DML представлен Count с полным счётчиком u64 в BigInteger. Повторный E закрывает прежний курсор плана на сервере.
3. `fetch(cursor, limit)` запрашивает через F от 1 до 1024 строк, проверяет всю порцию и возвращает строки со значениями Long, String или null. Пустой список строк означает конец выборки. `closeCursor(cursor)` отправляет X, `release(plan)` отправляет R. План и курсор принадлежат создавшей их сессии.
4. `ddl(sql)` передаёт команду D, `transaction(sql)` передаёт T. Выбор команд и режим фиксации задаёт вызывающий код. Учитывайте, что сервер может зафиксировать предыдущие изменения до ошибки DDL.
5. `close()` отправляет C, проверяет ответ и конец потока. Повторное закрытие безопасно. Сессию можно открыть в try-with-resources.

Для отмены вызовите `cancel(plan)` из другого потока. Метод отправляет K через отдельное соединение для текущего E данного плана. Значение false означает отсутствие активного запроса или ответ NO_REQUEST. Значение true подтверждает доставку сигнала. В обоих случаях окончательный результат определяет `execute`. Ошибка канала управления не закрывает основной канал.

Код штатной ошибки сервера доступен через `V6Session.ServerError.code()` и `SQLException.getMessage()`. После такой ошибки сессия пригодна для следующих команд. Обрыв, тайм-аут чтения или повреждённый ответ основного канала закрывают сессию с SQLNonTransientConnectionException. Когда ответ на запись потерян, результат неизвестен. Клиент не повторяет запрос. Проверьте состояние из другой сессии.
