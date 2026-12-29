# AltoraDB OCI 0.6.0 · автономный тест для Windows x86

Цель — выяснить, доходит ли PL/SQL Developer 15.0.3.2059 после локального OCIServerAttach до OCISessionBegin. В режиме -ProbeOnly -LocalAttach адаптер при создании окружения разрешает имитацию подключения только к точному адресу `127.0.0.1:1/ALTORA_P0`. DLL сравнивает длину и байты этого адреса локально. Сетевых запросов нет. Значения атрибутов имени и пароля не читаются и не сохраняются. Успешной аутентификации, рабочей сессии и SQL нет.

## Запуск только в одноразовой Windows VM

После испытаний в обычных настройках IDE сохранился путь к тестовой DLL. Причина пока не установлена. Флаг `-IsolatedTest` подтверждает выбор среды, сам он ничего не изолирует. Не используй рабочий профиль, сохранённые соединения и настоящие пароли. Не заменяй штатную oci.dll.

Собери и распакуй ZIP из раздела «Проверки на Linux». В гостевой Windows x64 установи тестовую IDE 15.0.3.2059 x86. Закрой её и открой PowerShell без повышения прав в каталоге распакованной сборки. Подготовь временный шаблон.

```powershell
$profileId = 'AltoraP0' + [guid]::NewGuid().ToString('N').Substring(0,12)
$prefs = Join-Path $env:TEMP "$profileId\Preferences"
New-Item -ItemType Directory -Path $prefs -ErrorAction Stop
$dll = (Resolve-Path '.\altora_oci_probe.dll').Path
$dll
$ide = Join-Path ${env:ProgramFiles(x86)} 'PLSQL Developer 15\plsqldev.exe'
& $ide NoConnectionList NoLoadDesktop NoPlugins "Registry=$profileId" "PREFPATH=$prefs"
```

Отмени вход. Укажи выведенный путь `$dll` в Preferences → Oracle → Connection → OCI Library. Сохрани настройки и закрой IDE. Если в каталоге `$prefs` не появились тестовые настройки, остановись. В том же окне PowerShell выполни команду.

```powershell
& "$env:WINDIR\SysWOW64\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy RemoteSigned -File .\Diagnose.ps1 -IsolatedTest -ProfileId $profileId -TemplateLibrary $dll -ProbeOnly -LocalAttach
```

1. Дождись PASS regression, PASS session и PASS baseline. Это самопроверки x86-клиента до запуска IDE.
2. В открывшемся тестовом окне введи только вымышленные значения. Username — `altora`, Password — `test`, Database — `127.0.0.1:1/ALTORA_P0`, Connect as — Normal. Не выбирай сохранённые подключения. Нажми OK один раз.
3. При достижении границы сессии ожидается `ALT-00002: AltoraDB local attach succeeded. Sessions are not available.` Если IDE остановилась раньше, сохрани фактический результат. Запомни фактический текст. Закрой сообщение и тестовую IDE. Не сохраняй пароль. Дождись End of test.
4. Отчёт записывается в соседнюю папку `reports` с именем `P0-Diagnostic-AltoraP0*.txt`. В строке IDE local показаны количества успешных подключений и привязок SERVER, вызовов OCISessionBegin и выдач ALT-00002. Строка Manifest SHA256 идентифицирует набор бинарных файлов. Отображение текста в окне проверяется отдельно.

## Варианты запуска

Скрипт ищет точный путь из `-TemplateLibrary` в шаблоне временных настроек и создаёт копию для нового прогона. После проверки удали одноразовую VM. Не публикуй полные настройки и отчёты.

Для воспроизведения ALT-00001 убери только `-LocalAttach`. Для сравнения со штатным клиентом замени оба флага `-ProbeOnly -LocalAttach` на `-OracleLibrary` с абсолютным путём к установленной 32-битной oci.dll. В режиме сравнения отменяй вход в обоих окнах без ввода данных.

## Реализация и границы проверки

- Одна DLL с 228 прямыми экспортами. Наблюдатель регистрирует обращения к GetProcAddress в запущенном им тестовом процессе. В журнал DLL попадают имена вызовов, режимы, типы дескрипторов, длины, номера записей и коды возврата. Аргументы со строками и адреса не журналируются.
- Поддерживаются OCIEnvCreate, OCIEnvInit, OCIEnvNlsCreate со штатной памятью, OCIHandleAlloc и OCIHandleFree. Удаление окружения освобождает его дочерние объекты. Пробы с пользовательскими аллокаторами возвращают ошибку. Обработка текста ограничена ASCII и UTF-16LE для тестового сообщения. OCIClientVersion возвращает версию адаптера 0.6.0.0.0.
- Выделяются локальные handles типов ERROR (2), SVCCTX (3), STMT (4), DESCRIBE (7), SERVER (8), SESSION (9), TRANS (10). Выделение не реализует функциональность соответствующей подсистемы. LOB, SQL, аутентификация и сетевой протокол не реализованы.
- OCIServerAttach проверяет принадлежность SERVER и ERROR одному окружению. В обычном режиме или при несовпадении адреса сохраняется отказ ALT-00001. При локальном успехе можно привязать SERVER к SVCCTX через OCIAttrSet, запросить его через OCIAttrGet и выполнить OCIServerDetach. OCISessionBegin с привязанным сервером возвращает −1 с ALT-00002. Удаление и повторное присоединение сервера сбрасывают связь.
- OCIErrorGet выдаёт код 1 либо 2 и текст для записи 1 этого ERROR. Для следующей записи возвращает 100. Повторное чтение первой записи разрешено. Для короткого буфера возвращает −1 с усечённым текстом. Неверный дескриптор даёт −2.
- Прочие функции остаются диагностическими заглушками. Для ociepgoe, ociepmsg, OCIPStreamFromXMLType, OCIPStreamRead и OCIPStreamClose при фактическом вызове сохраняется CALL_STOP и тестовый процесс завершается с кодом 74. INCOMPLETE или PARTIAL означает неполное наблюдение.
- В 0.4.0 журнал IDE содержал три группы из девяти вызовов. В контрактном тесте использованы пять предполагаемых типов и номера записей 1 и 2. Отдельная регрессия повторяет 15 строк CALL из отчёта 0.5.0, включая два ERROR и запросы первой записи с буферами 0 и 4001 байт. Сценарий session проверяет два цикла нового пути на синтетических данных. В журнале LOOKUP — запрос адреса, CALL — вход в функцию. Сведения из синтетических тестов не подтверждают результат на хосте.

Контракты сверены с документацией Oracle по [окружениям и подключению](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnoci/connect-authorize-and-initialize-functions.html), [дескрипторам](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnoci/handle-and-descriptor-functions.html) и [OCIErrorGet](https://docs.oracle.com/en/database/oracle/oracle-database/19/lnoci/miscellaneous-functions.html).

## Проверки на Linux

Из корня репозитория запусти `make check-oci`. Нужны Python 3, MinGW-w64 i686, Wine с Win32, Xvfb и PowerShell 7. Сценарий проверяет PE, матрицу адресов, контракты и весь путь до отчёта на имитаторе IDE. Исходный проект Rust 0.1.0 проверяется отдельно через `make check`. Для сборки ZIP после успешных тестов выполни `python3 -B tools/oci-diagnostics/package.py`.
