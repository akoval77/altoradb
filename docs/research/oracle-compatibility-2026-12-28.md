# СУБД с совместимостью с Oracle SQL и PL/SQL

Аналитическая записка для проекта собственной реляционной СУБД · 28 декабря 2026 г.

**Рекомендация.** Зафиксировать поведение Oracle Database 19c как основную цель для существующих приложений, а Oracle AI Database 26ai как вторую, развиваемую цель. Проверять оба профиля на одной кодовой базе. Опыт с 11g R2 использовать для подбора реальных сценариев. Собственный формат страниц, журнал, менеджер транзакций и исполнитель запросов оставляют нам свободу реализовать требуемое поведение своим способом.

## Как читать сравнение

Это обзор документации и исходников, доступных публично. Стендовых испытаний и проверки заявленных процентов не было. Сравниваются указанные версии и редакции. Пустое место в документации означает, что свойство надо проверить. Обзор охватывает 19 продуктов, включая российские средства миграции для сравнения.

- **Самостоятельное ядро** означает отдельную линию разработки движка. Наличие сторонних библиотек этому не мешает. Происхождение закрытого кода оценивается по доступным сведениям.
- **Производное ядро** означает происхождение от другого движка. Собственные оптимизаторы, хранилища и многолетняя переработка учитываются отдельно.
- **Прямое исполнение** означает, что сервер принимает исходный текст некоторого подмножества Oracle SQL или PL/SQL. Внутренняя трансляция в другой язык допустима. **Перенос** означает, что разработчик или конвертер предварительно меняет исходник.
- **Язык** указан для открытой части или базового ядра. Для шести публичных проектов дополнительно проверена статистика GitHub Languages. Она показывает состав репозитория, включая средства сборки и тесты. Для закрытых продуктов сведения из вторичных источников помечены отдельно. Язык клиентского драйвера не служит доказательством языка ядра.
- **Совместимость клиента** с OCI, JDBC, ODP.NET, сетевым протоколом, SQL*Plus и файлами Data Pump требует отдельных проверок. Успешный импорт схемы не доказывает корректность транзакций.

## Целевые версии

| Профиль | Что проверять | Обоснование |
|---|---|---|
| 11g R2, исторический | Старые схемы, последовательности и триггеры, (+), ROWNUM, CONNECT BY, существующие пакеты | Набор регрессий по реальным приложениям. Полный отдельный режим нужен только при выявленном расхождении с более новой версией. |
| 19c, основной | Поведение NUMBER, DATE, пустых строк, NLS, транзакций, ошибок и пакетов. Включить OFFSET/FETCH, LISTAGG(DISTINCT …), квалифицированные выражения PL/SQL | [Долгосрочная ветка](https://www.oracle.com/assets/lsp-tech-chart-069290.pdf#page=1). См. [SELECT](https://docs.oracle.com/en/database/oracle/oracle-database/19/sqlrf/SELECT.html), [LISTAGG](https://docs.oracle.com/en/database/oracle/oracle-database/19/dwhsg/release-changes.html) и [изменения PL/SQL](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnpls/release-changes.html). Huawei тоже использует [Oracle 19c для сравнения](https://support.huaweicloud.com/intl/en-us/productdesc-gaussdb/gaussdb_01_699.html). |
| 21c, дополнительные возможности | Нативный JSON, скалярные SQL-макросы | [Innovation Release](https://www.oracle.com/assets/lsp-tech-chart-069290.pdf#page=1). Разумно проверять [JSON](https://docs.oracle.com/en/database/oracle/oracle-database/21/adjsn/json-in-oracle-database.html) и [макросы](https://docs.oracle.com/en/database/oracle/oracle-database/21/lnpls/sql_macro-clause.html) по отдельности. |
| 26ai, современный | SQL BOOLEAN, SELECT без FROM, домены, JSON Relational Duality, VECTOR в SQL и PL/SQL, точный и приближённый поиск | [26ai сменила 23ai](https://www.oracle.com/database/faq/). [Обзор функций](https://docs.oracle.com/en/database/oracle/oracle-database/26/nfcoa/all-nfg.html) и [изменения в PL/SQL](https://docs.oracle.com/en/database/oracle/oracle-database/26/lnpls/release-changes.html). Oracle [объявила AI Vector Search ещё в 23ai](https://blogs.oracle.com/database/oracle-announces-general-availability-of-ai-vector-search-in-oracle-database-23ai). |

По [глобальной политике Oracle](https://www.oracle.com/assets/lsp-tech-chart-069290.pdf#page=1) Premier Support для 19c указан по декабрь 2029 г., для 21c по июль 2027 г., для 26ai Enterprise Edition по декабрь 2031 г. В документе есть исключения для отдельных платформ. Эти сроки не гарантируют доступность поддержки в России.

«Профиль» здесь означает наш набор ожидаемых результатов. У Oracle параметр [COMPATIBLE](https://docs.oracle.com/en/database/oracle/oracle-database/26/refrn/COMPATIBLE.html) связан в том числе с форматами данных на диске. Нельзя считать переключение этого параметра полной эмуляцией старого релиза.

## Сводная матрица

| Продукт | Происхождение | Язык ядра или открытой базы | Наиболее показательная возможность или граница |
|---|---|---|---|
| Digital Q.DataBase Onyx | PostgreSQL | C в основе | Прямой PL/SQL, пакеты и составные триггеры по данным разработчика |
| Postgres Pro Enterprise | PostgreSQL | C в основе | Пакеты в модели схем при переносе на PL/pgSQL |
| ЛИНТЕР | Самостоятельное | C/C++ по вторичному источнику | Иерархические запросы Oracle, собственный процедурный язык |
| Tantor SE | PostgreSQL | C в основе | Перенос с orafce |
| Pangolin | PostgreSQL | C в основе | В orafce нет переменных пакета |
| Jatoba | PostgreSQL | C в основе | Набор расширений для переноса |
| Arenadata DB | Greengage DB, PostgreSQL | C в основе | Аналитический движок и orafce |
| РЕД База Данных | Firebird | C++ и C в основе | Серверные процедуры Firebird |
| Tibero | Самостоятельное | C/C++ в составе продукта, вторичный источник | Свой процедурный движок, пакеты, триггеры |
| Db2 LUW | Самостоятельное | C/C++ по вторичному источнику | Профиль ORA, модули и PL/SQL |
| OceanBase EE | Самостоятельное | C++ в открытом сервере | Режим Oracle для арендатора только в коммерческой ветке из сравниваемых |
| Dameng DM8 | Самостоятельное по данным поставщика | Не подтверждён | Режим Oracle и пакеты DMSQL |
| EDB EPAS | PostgreSQL | C в основе | Иерархические запросы, SPL, FORALL с отличиями отката |
| IvorySQL | PostgreSQL | C | PL/iSQL, состояние пакетов |
| PolarDB for PostgreSQL | PostgreSQL | C в открытом сервере | Коллекции, пакеты, DBLink |
| GaussDB | Исторически Postgres-XC | Конкретная сборка не подтверждена | Подробные различия с Oracle 19c по методам |
| openGauss | PostgreSQL | C++ | ROWNUM, спецификации и тела пакетов |
| MariaDB | MySQL | C++ и C | Подмножество PL/SQL и синтаксис пакетов |
| KingbaseES | Не подтверждено в рамках обзора | Не подтверждён | Режим Oracle, триггеры, динамический SQL |

Ссылки на источники и границы применимости приведены ниже по каждому продукту.

## Российские продукты

### 1. Digital Q.DataBase, компонент Onyx, «Диасофт»

**Происхождение.** Линия PostgreSQL, у базового движка [C](https://github.com/postgres/postgres/blob/master/src/backend/tcop/postgres.c). В описании [релиза 19](https://database.diasoft.ru/mediacenter/news/diasoft-subd-digital-q-database-19/) указана база RuDB / PostgreSQL 19 именно для Pearl. Компонент Onyx реализует диалект Oracle. Отдельного подтверждения языка закрытой части Onyx нет. Версия Digital Q.DataBase 19 и Oracle Database 19c имеют разные системы нумерации.

**Прямое исполнение.** В материалах [показа 10 декабря](https://database.diasoft.ru/mediacenter/news/diasoft-provel-zakrytyy-pokaz-rossiyskikh-subd/) разработчик сообщает о поддержке создания PL/SQL-пакетов, воспроизведении функциональности 85 пакетов DBMS и UTL и оценке 86% совместимости с Oracle 26ai. В [описании предыдущего релиза](https://q.diasoft.ru/mediacenter/news/digital-q-database-novye-vozmozhnosti-dlya-uproshcheniya-migratsii-s-zarubezhnykh-subd/) перечислены ассоциативные массивы, SYS_CONTEXT, DBMS_SQL, DBMS_LOCK и другие пакеты. В релизе 19 заявлены составные триггеры, невидимые индексы и столбцы, индекс-организованные таблицы и прямой импорт дампов Data Pump 11.2–23ai.

**Ограничение доказательств.** Не нашёл общедоступного воспроизводимого набора для расчёта 86%. Нельзя из него выводить долю переносимых приложений или складывать числа пакетов из разных объявлений. Сам разработчик [рекомендует пилот](https://database.diasoft.ru/mediacenter/knowledge/sovmestimost-s-oracle-pl-sql-kak-reshaetsya-vopros-perenosa-koda/). Первый российский кандидат для проверки на неизменённом прикладном пакете с состоянием, обработкой ошибок и динамическим SQL.

### 2. Postgres Pro Enterprise 18

**Происхождение.** PostgreSQL, базовое ядро на C. [ora2pgpro](https://postgrespro.ru/docs/ora2pgpro/23/ch01) автоматизирует перенос. [Руководство по пакетам](https://postgrespro.ru/docs/enterprise/18/packages-overview?lang=ru) даёт особенно полезное сравнение исходника на PL/SQL и реализации на PL/pgSQL. Есть CREATE PACKAGE, инициализация и глобальные переменные. Внутри пакет занимает схему, а инициализатор оформляется функцией `__init__`.

**Последствие.** В Oracle два владельца могут иметь одноимённые пакеты. При переносе в такую модель придётся разрешать конфликт имён. Это хороший пример различия между поддержкой конструкции и сохранением модели объектов. Для нашего ядра стоит с самого начала моделировать владельца, пакет, спецификацию, тело и состояние отдельно.

### 3. ЛИНТЕР, РЕЛЭКС

[Самостоятельное семейство](https://relex.ru/dbms/). [Вторичный источник](https://en.wikipedia.org/wiki/Linter_SQL_RDBMS) указывает C/C++ для продукта, разбивку по компонентам ядра подтвердить не удалось. Документированы [CONNECT BY и ORDER SIBLINGS BY](https://linter.ru/ru/documentations//faq/faq-kakoi-sintaksis-dlya-ierarhicheskih-zaprosov-podderzhivaet-subd-linter/) с ограничениями и [внешнее соединение (+)](https://linter.ru/ru/documentations/v6/manual/spravochnik-po-sql-predikat-vneshnego-soedineniya-v-stile-oracle/). Реализован [свой процедурный язык](https://linter.ru/documentation/information/pdf/proc.pdf). Публичного подтверждения приёма произвольных исходных PACKAGE и PACKAGE BODY Oracle не нашёл. В российской части обзора это важный пример самостоятельного движка с выборочной совместимостью на уровне SQL.

### 4–8. Российские продукты с отдельными механизмами переноса

| Продукт | Линия ядра и язык базы | Что подтверждено |
|---|---|---|
| [Tantor SE 17](https://docs.tantorlabs.ru/tdb/ru/17_12/se/orafce.html) | PostgreSQL, C | orafce, руководство по преобразованию пакетов в схемы. Эта оценка относится к указанной редакции. |
| [Platform V Pangolin 6.5](https://platformv.sbertech.ru/docs/public/PSQ/6.5.0/common/documents/extensions/orafce.html) | PostgreSQL, C | Функции, типы и части пакетов через orafce. Описано ограничение на переменные пакета. Процедурный код на PL/pgSQL. |
| [Jatoba](https://jatoba.ru/opisanie.pdf) | PostgreSQL, C | В разделе 3.8 описаны расширения для совместимости и миграции. Наличие функций Oracle само по себе не демонстрирует компилятор PL/SQL. |
| [Arenadata DB](https://docs.arenadata.io/ru/ADB/current/concept/data-model/index.html) | Greengage DB, линия PostgreSQL, базовый язык C | Аналитическая MPP-СУБД. В [списке расширений](https://docs.arenadata.io/ru/ADB/current/references/extensions.html) есть orafce. Прикладные OLTP-пакеты нужно оценивать отдельно. |
| [РЕД База Данных](https://rdb.red-soft.ru/base/base-rdb.pdf#page=2) | [Firebird](https://github.com/firebirdsql/firebird), C++ и C | [Собственные хранимые процедуры](https://rdb.red-soft.ru/base/uchebnye-posobiya/izuchenie-razrabotki-khranimykh-protsedur-3159/) семейства Firebird. Подтверждения прямого исполнения Oracle PL/SQL для рассмотренной редакции нет. |

Среди проверенных российских продуктов я не нашёл публично документированного совпадения всех трёх условий сразу — самостоятельное происхождение ядра, широкий прямой приём PL/SQL и воспроизводимый публичный набор проверок семантики Oracle. Это граница данного обзора, а не утверждение обо всём рынке.

## Самостоятельные зарубежные движки

### 9. Tibero, Южная Корея

[Производитель](https://www.tibero.com/ko/products/Tibero) описывает собственный движок, кластер TAC с общими дисками и реализацию Oracle-синтаксиса. [DBDB](https://dbdb.io/db/tibero/revisions/8) перечисляет C, C++ и другие языки для продукта. Доля каждого в современном закрытом ядре неизвестна.

[Документированы](https://www.tibero.com/en/products/tibero) Oracle SQL, PL/SQL, пакеты и триггеры. Линия процедурного движка tbPSM имеет [собственное руководство](https://www.tmaxtibero.com/img/service/pdf/Tibero%204%20SP1%20tbPSM%20Reference%20Guide_v2.1.4.pdf), старую версию которого можно использовать лишь как исторический источник. Практическое ограничение из [инструкции по переносу](https://docs.tibero.com/technical-guides/getting-started/upgrade/source-db-operations) — для объектов с обёрнутым кодом (wrapped PL/SQL) нужны исходные определения и ручное создание. Для пилота особенно интересны пользовательские типы, перегруженные процедуры и обработка ошибок. Из рассмотренных систем это близкий архитектурный ориентир для самостоятельной классической OLTP-СУБД.

### 10. IBM Db2 LUW 11.5

Отдельная линия IBM, по [DBDB](https://dbdb.io/db/db2/revisions/16) C/C++. У IBM есть семейства Db2 для разных платформ. Ниже речь о Linux, Unix и Windows.

[Руководство по совместимости](https://public.dhe.ibm.com/ps/products/db2/info/vr115/pdf/en_US/db2_oracle_compat_115.pdf) описывает DB2_COMPATIBILITY_VECTOR, в том числе настройку ORA, поддержку NUMBER, VARCHAR2, семантики DATE, DUAL, ROWNUM и иерархических запросов. [IBM Redbook](https://www.redbooks.ibm.com/redbooks/pdfs/sg247736.pdf) показывает связь пакетов PL/SQL и модулей SQL, разделение публичной спецификации и тела. У функции в конкретной конфигурации могут быть ограничения, например недоступен DEFAULT у INOUT-параметра. Урок для проекта — нужные свойства удобно проверять по одному и фиксировать параметры создания БД.

### 11. OceanBase Enterprise Edition

Самостоятельная распределённая СУБД. В [открытом сервере](https://github.com/oceanbase/oceanbase) преобладает C++. По [сравнению редакций от производителя](https://en.oceanbase.com/compare/oceanbase-vs-oracle-database) диалект задаётся для конкретного арендатора (tenant). В режиме Oracle есть процедуры, пакеты и триггеры. Среди отличий прямо названа условная компиляция PL. Пакет с директивами $IF заслуживает отдельного теста.

Открытая редакция не предоставляет Oracle-режим. По её исходникам можно изучать устройство распределённого движка. Проверять полноту реализации коммерческого PL-компилятора по ним нельзя.

### 12. Dameng DM8

[Разработчик заявляет независимое происхождение кода](https://eco.dameng.com/document/dm/zh-cn/faq/faq-dm-product). Уверенного первичного источника по основному языку ядра не нашёл. [COMPATIBLE_MODE=2](https://eco.dameng.com/community/training/1d8e1c3094e8ad17e154882cd3e121b3) включает отдельные правила Oracle, включая отношение к пустой строке. [Собственный DMSQL](https://eco.dameng.com/document/dm/zh-cn/pm/package.html) поддерживает спецификацию и тело пакета, процедуры и функции. Важная граница — похожий синтаксис пакета ещё не даёт оснований считать, что любой PL/SQL принимается без преобразования. Проверять нужно вместе с настройками конкретного экземпляра.

## Производные ядра и продукты с недостатком публичных данных

### 13. EDB Postgres Advanced Server (EPAS)

[EPAS](https://www.enterprisedb.com/docs/epas/17/fundamentals/epas_fundamentals/epas_compat_ora_dev_guide/) построен на PostgreSQL, базовый язык C. Реализованы отдельный режим совместимости, [иерархические запросы](https://www.enterprisedb.com/docs/epas/17/fundamentals/sql_fundamentals/03_advanced_concepts/05_hierarchical_queries/), процедурный язык SPL, коллекции, BULK COLLECT, FORALL и SAVE EXCEPTIONS. Есть [автономные транзакции](https://www.enterprisedb.com/docs/epas/15/application_programming/epas_compat_spl/06_transaction_control/03_pragma_autonomous_transaction/). Это подходящий образец подробной документации о границах совместимости.

**Почему даже прошедшего компиляцию пакета недостаточно.** Для EPAS 17 [описано отличие FORALL](https://www.enterprisedb.com/docs/epas/17/application_programming/epas_compat_spl/12_working_with_collections/03_using_the_forall_statement/) по откату изменений при исключении. В [Oracle 19c](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnpls/bulk-sql-and-bulk-binding.html) для FORALL без SAVE EXCEPTIONS результат зависит от того, перехвачена ли ошибка. При обработанном исключении сохраняются изменения предыдущих успешных итераций, их можно явно зафиксировать или откатить. При необработанном исключении предыдущие итерации откатываются. EPAS 17 документирует откат всех изменений текущего FORALL в описанном случае. В конкретной версии это стоит проверять запросом к таблице.

### 14. IvorySQL

[Открытая ветка PostgreSQL](https://github.com/IvorySQL/IvorySQL), преобладает C. Переключатель ivorysql.compatible_mode, [совместимые типы и функции](https://docs.ivorysql.org/en/ivorysql-doc/master/oracle_compatibility/builtin_types_functions), [PL/iSQL](https://docs.ivorysql.org/en/ivorysql-doc/master/developer_guide) с процедурами, функциями, триггерами, PACKAGE и PACKAGE BODY. В [документации v6.0](https://docs.ivorysql.org/en/ivorysql-doc/v6.0/oracle_compatibility/compat_reset_package_api) описан DBMS_SESSION.RESET_PACKAGE и его влияние на состояние пакетов текущего соединения.

Хорошая открытая база для исследования жизненного цикла пакета и сравнения с пакетами Postgres Pro. Для своего независимого движка используем наблюдения и собственные тесты. Возможность заимствовать код требует отдельной проверки лицензии.

### 15. PolarDB for PostgreSQL (Compatible with Oracle), Alibaba Cloud

В [открытой ветке PolarDB for PostgreSQL](https://github.com/polardb/PolarDB-for-PostgreSQL) основной язык C. Язык и состав всех частей облачного Oracle-режима отдельно не подтверждены. По [матрице совместимости](https://www.alibabacloud.com/help/en/polardb/polardb-for-oracle/oracle-compatibility) есть иерархические запросы, синонимы, последовательности, ROWNUM, DECODE, NVL и вложенные таблицы. [Заявлено](https://www.alibabacloud.com/help/en/polardb/polardb-for-oracle/high-compatibility) создание пакетов и поддержка многомерных коллекций.

Alibaba приводит показатель **свыше 95% синтаксической совместимости** по оценкам ADAM на проектах миграции. Это показатель своего набора исходников. Сравнение с 86% Onyx как двух мест в рейтинге методически неверно.

### 16. Huawei GaussDB

[Huawei описывает](https://support.huaweicloud.com/intl/en-us/gaussdb_faq/gaussdb_01_366.html) происхождение раннего ядра от Postgres-XC на базе PostgreSQL 9.2, последующую переработку оптимизатора и хранения. Язык конкретной закрытой сборки не подтверждён. Состав openGauss нельзя целиком переносить на GaussDB.

[Матрица сравнения с 19c](https://support.huaweicloud.com/intl/en-us/productdesc-gaussdb/gaussdb_01_699.html) охватывает SQL, объекты, PL/SQL и пакеты. Для распределённой редакции 8.x описаны [коллекции и записи, ограничения предопределённых констант и типов](https://support.huaweicloud.com/intl/en-us/distributed-compatibility-v8-gaussdb/gaussdb_19_0019.html). В [таблице методов DBMS_LOB](https://support.huaweicloud.com/intl/en-us/distributed-compatibility-v8-gaussdb/gaussdb_19_0031.html) CLOB2FILE и ряд операций с файлами помечены как неподдерживаемые. Эту гранулярность стоит взять за образец.

### 17. openGauss

[Происхождение от PostgreSQL](https://docs.opengauss.org/en/docs/7.0.0-RC3/database_administration_guide/extended_fdw_and_other_opengauss_features.html), [открытый сервер](https://github.com/opengauss-mirror/openGauss-server) преимущественно на C++. Есть [ROWNUM](https://docs.opengauss.org/en/docs/7.0.0/characteristic_description/pseudocolumn_rownum.html), [спецификация и тело пакета](https://docs.opengauss.org/en/docs/7.0.0-RC3/sql_reference/package.html), разделение видимых и внутренних элементов. Документация указывает ограничения курсоров с параметрами. Важно различать версию, режим совместимости и топологию инсталляции. В частности, сведения о пакетах взяты из справки 7.0.0-RC3.

### 18. MariaDB Server

[Линия MySQL, C++ и C](https://github.com/MariaDB/server). В режиме SQL_MODE=ORACLE есть [MINUS](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/set-operations/minus), синтаксис [CREATE PACKAGE](https://mariadb.com/docs/server/reference/sql-statements/data-definition/create/create-package) и [CREATE PACKAGE BODY](https://mariadb.com/docs/server/reference/sql-statements/data-definition/create/create-package-body). [Инструкция по миграции](https://mariadb.com/resources/white-papers/migration-guide-oracle-to-mariadb/) описывает подмножество PL/SQL и ограничение Oracle Advanced Queuing. Полезна для проверки того, как далеко можно зайти с диалектом поверх движка иной архитектуры.

### 19. KingbaseES V8

[Руководство по режиму Oracle](https://help.kingbase.com.cn/v8/development/develop-transfer/kes-vs-oracle/overview.html) заявляет типы, псевдостолбцы, конструкции SQL, анонимные блоки, триггеры, динамический SQL, встроенные пакеты и DBLink. Достаточных доказательств для вывода о происхождении и языке современного закрытого ядра в рамках обзора не получено. В подсчёт самостоятельных ядер продукт не включён. Заявление о покрытии распространённых возможностей важно проверять на собственном коде.

## Что это означает для нашей архитектуры

1. **Разделить SQL и PL/SQL.** Общий каталог типов и объектов, отдельные правила разрешения имён, преобразований и областей видимости. Учитывать, что в 19c BOOLEAN в PL/SQL и возможность объявления столбца BOOLEAN в современной SQL-схеме — разные требования.
2. **Ввести полноценные объекты пакетов.** Хранить спецификацию, тело и зависимости отдельно. [Состояние](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnpls/package-state.html) обычного пакета относится к сессии. Оно не должно случайно смешиваться с данными транзакции или состоянием другого соединения.
3. **Спроектировать обработку ошибок вместе с исполнителем DML.** Нужны границы оператора, итерации и транзакции, точки сохранения и информация об ошибках. Наглядный тест — FORALL из примера EPAS.
4. **Предусмотреть расширяемые типы, функции и индексы.** Для современного профиля сначала точный [VECTOR_DISTANCE](https://docs.oracle.com/en/database/oracle/oracle-database/26/vecse/vector_distance.html) с контрольным перебором по строкам. Потом [индексы HNSW и IVF](https://docs.oracle.com/en/database/oracle/oracle-database/26/vecse/guidelines-using-vector-indexes.html) с измерением полноты выдачи, задержки, памяти и восстановления. Хранение готовых векторов и поиск по ним можно проверять локально без запросов к языковой модели.
5. **Разделить уровни обещаний пользователю.** Указать, запускается ли исходник напрямую, проходит ли конвертацию, совпадают ли результаты и побочные эффекты, каким драйвером можно подключиться. Поддержку Oracle-форматов файлов и сетевого протокола выделить в независимые задачи.

## Первый набор проверок для сравнения движков

Это предложение для будущего эксперимента. Тесты не запускались. Наборы данных синтетические. До сравнения фиксируем редакцию, версию с обновлениями, режим, клиент, автокоммит, кодировку, часовой пояс, NLS и уровень изоляции. Для каждого сценария храним исходный текст и, если требовалось преобразование, его результат и разницу между ними.

| № | Сценарий | Что записать |
|---|---|---|
| 01 | Пустая строка, NULL, конкатенация, DECODE и NVL | Значение, признак NULL, тип результата и ошибка преобразования |
| 02 | NUMBER(p,s), отрицательный scale, округление на границе точности | Значение без потери точности и момент ошибки |
| 03 | DATE со временем, вычитание дат, ADD_MONTHS, разный NLS | Время до секунд, тип разницы, последний день месяца |
| 04 | ROWNUM до сортировки и с подзапросом, FETCH FIRST | Набор ключей, полный порядок там, где он задан |
| 05 | CONNECT BY NOCYCLE, PRIOR, LEVEL, ORDER SIBLINGS BY | Порядок обхода, цикл, глубина и дубли |
| 06 | Аналитическое окно с равными ключами и LISTAGG DISTINCT | Значения по строкам, порядок, переполнение |
| 07 | Два владельца и одноимённые пакеты, PUBLIC и PRIVATE элементы | Компиляция, разрешение имён, права, перегрузка |
| 08 | Пакет-счётчик из двух сессий, ROLLBACK и изменение тела | Изоляция сессий, инициализация, сброс, инвалидация |
| 09 | BULK COLLECT, FORALL, повтор первичного ключа | Какие строки сохранились после обработанной ошибки |
| 10 | FORALL SAVE EXCEPTIONS с несколькими ошибками | Номера итераций, коды ошибок и успешные строки |
| 11 | Автономный журнал ошибок и откат родительской транзакции | Видимость из второй сессии и устойчивость записи |
| 12 | EXECUTE IMMEDIATE, параметры IN/OUT, RETURNING, REF CURSOR | Типы и значения параметров, срок жизни курсора |
| 13 | Одновременные UPDATE, SELECT FOR UPDATE, NOWAIT и DDL | Ожидания, ошибки, видимость, границы фиксации |
| 14 | Составной триггер и многострочный UPDATE | Число и порядок вызовов, состояние на уровне оператора |
| 15 | Перезапуск сервера после подтверждённого COMMIT и до него | Восстановление подтверждённых изменений, отсутствие грязных данных |
| 16 | SQL BOOLEAN, SELECT без FROM и нативный JSON | Разные ожидаемые результаты для целевых профилей |
| 17 | VECTOR_DISTANCE и приблизительный поиск | Контрольные расстояния, recall@k относительно точного поиска, время и память |

### Минимальная проба с обработанной ошибкой FORALL

Пользоваться в отдельной пустой тестовой схеме. Слеш на отдельной строке относится к клиенту наподобие SQL*Plus. Когда блок отправляется через API, клиентский разделитель убирают.

```sql
CREATE TABLE probe_bulk (id NUMBER PRIMARY KEY);

DECLARE
  TYPE ids_t IS TABLE OF NUMBER;
  ids ids_t := ids_t(10, 20, 10, 30);
BEGIN
  FORALL i IN 1 .. ids.COUNT
    INSERT INTO probe_bulk(id) VALUES (ids(i));
EXCEPTION
  WHEN DUP_VAL_ON_INDEX THEN
    NULL;
END;
/

SELECT id FROM probe_bulk ORDER BY id;
ROLLBACK;
SELECT COUNT(*) FROM probe_bulk;
```

Ожидание по [описанию Oracle 19c](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnpls/bulk-sql-and-bulk-binding.html) при отключённом автокоммите — в текущей сессии видны 10 и 20. Третья операция нарушает уникальность, обработчик перехватывает исключение, четвёртая не выполняется. После ROLLBACK таблица пуста. Отдельные прогоны нужны для необработанного исключения и SAVE EXCEPTIONS. Различать отказ компиляции и успешное выполнение с неправильными строками.

### Как представлять результат

Для каждой версии публиковать пять чисел — сколько тестов применимо, сколько запустили, сколько исходников приняты без преобразования, сколько дают правильное поведение без преобразования и сколько дополнительно проходят после конвертации. Непроверенные сценарии показывать отдельно. Различия, способные повредить данные, блокируют выпуск независимо от общего процента.

В первом пилоте имеет смысл использовать одну небольшую модель счетов и проводок. Пакет проводок проверит именование, перегрузки и транзакции. Пакет загрузки проверит FORALL. Журнал ошибок проверит автономные транзакции. Затем те же остатки и проводки можно сверить после аварийного перезапуска. Для этого не требуется заранее реализовать весь PL/SQL.
