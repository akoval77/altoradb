//! Владение базой, экземпляром и ресурсами сессий. Номера сессий, операторов и курсоров уникальны в процессе.
use crate::{
    builtin::Inputs,
    parameter::Binds,
    parser::{self, PrepareMode, StatementPlan},
    result::{convert, ResultDescription, ResultRows},
    select::{join::JoinCursor, Plan, TableCursor},
    storage, AccessPath, Checkpoint, ColumnType, DbmsOutput, Error, Execution, JoinOptions,
    OutputBind, OutputParam, Parameter, PredicateOptions, PrincipalId, Privilege, ResultValue,
    SchemaId, TypedCursor, Value, TYPE_MISMATCH,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// Счётчик выдаёт уникальные номера, но не публикует состояние объектов.
static LAST_ID: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_id(counter: &AtomicU64) -> Result<u64, Error> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|previous| previous + 1)
        .map_err(|_| Error("ID_EXHAUSTED"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DatabaseId([u8; 16]);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstanceId([u8; 16]);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatementId(u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CursorId(u64);

/// Ошибка открытия и, если началось чтение групп, позиция начала
/// проверяемой группы либо граница восстановления при ошибке завершения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenError {
    pub error: Error,
    pub group_lsn: Option<u64>,
}

impl From<Error> for OpenError {
    fn from(error: Error) -> Self {
        Self {
            error,
            group_lsn: None,
        }
    }
}

pub(crate) fn initial_catalog(id: [u8; 16]) -> crate::table_catalog::TableCatalog {
    crate::table_catalog::TableCatalog::new(DatabaseId(id))
}

/// База передаётся одному экземпляру по значению.
pub struct Database {
    #[cfg(any(test, feature = "journal-test"))]
    probe: Option<crate::journal_test::JournalProbe>,
    storage: storage::Storage,
    tables: crate::table_catalog::TableCatalog,
    typed: bool,
    #[cfg(test)]
    catalog: fixture::Catalog,
}

impl Database {
    /// Создаёт изолированную временную базу в памяти.
    pub fn new() -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::temporary()?))
    }

    /// Отдельная база в памяти с определениями NUMBER(p,s) и DATE.
    /// Доступны словарь, описание проекции, чтение и изменение строк.
    pub fn new_typed() -> Result<Self, Error> {
        Ok(Self {
            typed: true,
            ..Self::new()?
        })
    }

    /// Создаёт новый каталог базы. Существующий путь не меняет.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::create(path.as_ref())?))
    }

    /// Создаёт новую базу с журналом и контрольными точками v3 для пакетов.
    /// Старые версии ядра эту базу не откроют. Существующий путь не меняется.
    pub fn create_with_packages(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::create_version(
            path.as_ref(),
            crate::journal::codec::WalVersion::V3,
        )?))
    }

    /// Создаёт новую БД v3 с WAL v4 для NUMBER(p,s), DATE, прав и пакетов.
    pub fn create_typed(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::create_version(
            path.as_ref(),
            crate::journal::codec::WalVersion::V4,
        )?))
    }

    /// Открывает только БД v3. Автоматической миграции нет.
    pub fn open_typed(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_typed_with_diagnostics(path).map_err(|e| e.error)
    }

    /// Как open_with_diagnostics, для БД v3 с журналом v4.
    pub fn open_typed_with_diagnostics(path: impl AsRef<Path>) -> Result<Self, OpenError> {
        let (storage, tables) = storage::Storage::open_typed(path.as_ref())?;
        Ok(Self::with_tables(storage, tables))
    }

    #[cfg(test)]
    pub(crate) fn create_typed_functions(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::create_version(
            path.as_ref(),
            crate::journal::codec::WalVersion::V5,
        )?))
    }

    #[cfg(test)]
    pub(crate) fn open_typed_functions(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_typed_functions_with_diagnostics(path).map_err(|e| e.error)
    }

    #[cfg(test)]
    pub(crate) fn open_typed_functions_with_diagnostics(
        path: impl AsRef<Path>,
    ) -> Result<Self, OpenError> {
        let (storage, tables) = storage::Storage::open_typed_functions(path.as_ref())?;
        Ok(Self::with_tables(storage, tables))
    }

    /// Открывает существующую базу с исключительной блокировкой.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with_diagnostics(path).map_err(|e| e.error)
    }

    /// Восстанавливает каталог и данные из WAL, при ошибке сообщает границу группы.
    /// Неполная последняя группа отбрасывается только после проверки журнала.
    pub fn open_with_diagnostics(path: impl AsRef<Path>) -> Result<Self, OpenError> {
        let (storage, tables) = storage::Storage::open(path.as_ref())?;
        Ok(Self::with_tables(storage, tables))
    }

    fn from_storage(storage: storage::Storage) -> Self {
        let tables = initial_catalog(storage.id);
        Self::with_tables(storage, tables)
    }

    fn with_tables(
        mut storage: storage::Storage,
        mut tables: crate::table_catalog::TableCatalog,
    ) -> Self {
        let mut typed = false;
        if let crate::journal::file::Journal::Disk(file) =
            &storage.writer.get_mut().unwrap().journal
        {
            tables.set_wal(file.version);
            typed = file.version.typed();
        }
        #[cfg(any(test, feature = "journal-test"))]
        let probe = match &storage.writer.lock().unwrap().journal {
            crate::journal::file::Journal::Disk(file) => Some(file.probe.clone()),
            _ => None,
        };
        Self {
            #[cfg(any(test, feature = "journal-test"))]
            probe,
            tables,
            storage,
            typed,
            #[cfg(test)]
            catalog: fixture::Catalog::default(),
        }
    }

    #[cfg(any(test, feature = "journal-test"))]
    pub fn journal_probe(&self) -> Option<crate::journal_test::JournalProbe> {
        self.probe.clone()
    }

    pub fn id(&self) -> DatabaseId {
        DatabaseId(self.storage.id)
    }
}

/// Сессии разделяют ссылку на экземпляр. Сам экземпляр не удерживает сессии.
pub struct Instance {
    id: InstanceId,
    database: Database,
}

impl Instance {
    pub fn new(database: Database) -> Result<Arc<Self>, Error> {
        Ok(Arc::new(Self {
            id: InstanceId(storage::random_id()?),
            database,
        }))
    }

    pub fn id(&self) -> InstanceId {
        self.id
    }

    /// Сохраняет подтверждённое состояние дисковой базы без сокращения журнала.
    pub fn checkpoint(&self) -> Result<(), Error> {
        crate::checkpoint::publish(&self.database.storage, &self.database.tables)
    }

    pub fn database_id(&self) -> DatabaseId {
        self.database.id()
    }

    /// Доверенный инициализатор создаёт пользователя вместе с одноимённой схемой.
    pub fn create_principal(&self, name: &str) -> Result<PrincipalId, Error> {
        let writer = storage::Writer::metadata(&self.database.storage.writer)?;
        self.database.tables.create_principal(
            writer,
            self.database_id(),
            parser::ddl::identifier(name)?,
        )
    }

    /// Создаёт дополнительную схему существующего пользователя.
    pub fn create_schema(&self, name: &str, owner: &str) -> Result<SchemaId, Error> {
        let writer = storage::Writer::metadata(&self.database.storage.writer)?;
        self.database.tables.create_schema(
            writer,
            parser::ddl::identifier(name)?,
            &parser::ddl::identifier(owner)?,
        )
    }

    /// Совместимый локальный сеанс ALTORA, в том числе для TCP.
    pub fn open_session(self: &Arc<Self>) -> Result<Session, Error> {
        self.open_session_as(crate::catalog::LOCAL_USER)
    }

    /// Только для доверенного кода, который уже установил личность пользователя.
    pub fn open_session_as(self: &Arc<Self>, user: &str) -> Result<Session, Error> {
        let user = parser::ddl::identifier(user)?;
        let (principal, schema_id) = self.database.tables.principal(&user)?;
        Ok(Session {
            id: SessionId(next_id(&LAST_ID)?),
            instance: Arc::clone(self),
            principal,
            schema_id,
            schema: user.clone(),
            user,
            manual: false,
            package_dictionary: false,
            package_functions: false,
            package_insert: false,
            package_update: false,
            package_delete: false,
            #[cfg(any(test, feature = "journal-test"))]
            request: None,
            #[cfg(any(test, feature = "journal-test"))]
            published: Default::default(),
            prepared: Vec::new(),
            dbms_output: DbmsOutput::default(),
            packages: Default::default(),
        })
    }
}

/// Метаданные действуют до изменения состояния сессии.
#[derive(Debug)]
pub struct Description<'a> {
    pub columns: &'a [String],
    pub column_types: &'a [ColumnType],
    pub descriptors: &'a [crate::Descriptor],
    pub params: &'a [String],
}

impl SessionId {
    pub fn number(self) -> u64 {
        self.0
    }
}

impl StatementId {
    pub fn number(self) -> u64 {
        self.0
    }
}

impl CursorId {
    pub fn number(self) -> u64 {
        self.0
    }
}

pub(crate) enum ResultCursor {
    Materialized(TypedCursor),
    Table(TableCursor),
    Join(JoinCursor),
}

impl ResultCursor {
    fn fetch(&mut self, desc: &Description<'_>, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        match self {
            ResultCursor::Materialized(cursor) => {
                crate::check_fetch_limit(limit)?;
                desc.check_rows(&cursor.rows.as_slice()[..limit.min(cursor.rows.len())])?;
                cursor.fetch(limit)
            }
            ResultCursor::Table(cursor) => {
                desc.check_width(cursor.width())?;
                cursor.fetch(limit)
            }
            ResultCursor::Join(cursor) => {
                desc.check_width(cursor.width())?;
                cursor.fetch(limit)
            }
        }
    }
}

// Снимок и резерв принадлежат выполняющемуся блоку. В реестре сессии
// нет ни оператора, ни курсора, который клиент мог бы закрыть или прочитать.
pub(crate) struct InnerCursor<'p> {
    cursor: ResultCursor,
    desc: Description<'p>,
    pub(crate) bytes: usize,
}

impl InnerCursor<'_> {
    pub(crate) fn next_row(&mut self) -> Result<Option<Vec<Value>>, Error> {
        Ok(self.cursor.fetch(&self.desc, 1)?.pop())
    }
}

enum RunCursor {
    Legacy(ResultCursor),
    Extended(ResultRows),
    // Таблицы, JOIN и словарь сохраняют прежний резерв проекции.
    Converted(ResultCursor),
}

#[derive(Clone, Copy)]
enum SelectMode {
    Legacy,
    Extended,
    Analyze(AccessPath, JoinOptions),
}

struct Run {
    id: CursorId,
    cursor: RunCursor,
    bytes: usize,
}

/// Вид оператора в реестре сессии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Select,
    Insert,
    Update,
    Delete,
    Output,
}

/// SELECT открывает курсор, DML возвращает число изменённых строк.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Cursor(CursorId),
    Affected(u64),
}

impl StatementPlan {
    fn describe_result(&self) -> Result<ResultDescription<'_>, Error> {
        match self {
            Self::Select(Plan::Dual(plan)) => plan.describe(),
            _ => self.describe().map(Into::into),
        }
    }

    fn kind(&self) -> StatementKind {
        match self {
            Self::Select(_) => StatementKind::Select,
            Self::Insert(_, _) => StatementKind::Insert,
            Self::Change(plan) => plan.kind(),
            Self::Output(_) => StatementKind::Output,
        }
    }

    fn describe(&self) -> Result<Description<'_>, Error> {
        let params = match self {
            Self::Select(plan) => return plan.describe(),
            Self::Insert(_, plan) => &plan.params,
            Self::Change(plan) => plan.params(),
            Self::Output(plan) => &plan.names,
        };
        Ok(Description {
            columns: &[],
            column_types: &[],
            descriptors: &[],
            params,
        })
    }
}

struct Prepared {
    id: StatementId,
    plan: StatementPlan,
    cursor: Option<Run>,
}

/// Каждый план владеет не более чем одним запуском. Drop освобождает все планы.
pub struct Session {
    id: SessionId,
    principal: PrincipalId,
    user: String,
    schema_id: SchemaId,
    schema: String,
    instance: Arc<Instance>,
    pub(super) manual: bool,
    pub(crate) package_dictionary: bool,
    pub(crate) package_functions: bool,
    pub(crate) package_insert: bool,
    pub(crate) package_update: bool,
    pub(crate) package_delete: bool,
    #[cfg(any(test, feature = "journal-test"))]
    pub(super) request: Option<(u64, u64)>,
    #[cfg(any(test, feature = "journal-test"))]
    pub(super) published: std::sync::Mutex<Option<(u64, u64)>>,
    prepared: Vec<Prepared>,
    dbms_output: DbmsOutput,
    packages: crate::table_catalog::PackageStates,
}

const NO_STATEMENT: Error = Error("NO_STATEMENT");
const NO_CURSOR: Error = Error("NO_CURSOR");
const MAX_STATEMENTS: usize = 16;
const MAX_RESULTS: usize = 2 << 20;

// Резервируем объём до закрытия запуска, включая уже выданные строки.
// Встроенные источники при выполнении создают ровно одну строку на ветвь.
fn result_bytes(cursor: &TypedCursor) -> usize {
    let rows = cursor.rows.as_slice();
    let mut bytes = std::mem::size_of_val(rows);
    for row in rows {
        bytes += row.capacity() * size_of::<Value>();
        for value in row {
            if let Value::Text(text) = value {
                bytes += text.capacity();
            }
        }
    }
    bytes
}

impl Session {
    /// Включает словарь пакетов только для вновь подготовленных запросов.
    pub fn enable_package_dictionary(&mut self) {
        self.package_dictionary = true;
    }

    /// Разрешает публикацию и вызов публичных функций в памяти.
    /// Не меняет поддержку формата на диске, права записи и видимость словаря.
    pub fn enable_package_functions(&mut self) {
        self.package_functions = true;
    }

    /// Разрешает вызов процедур с INSERT. Для их исполнения отдельно требуется
    /// `enable_transactions()`. Решение о COMMIT или ROLLBACK остаётся у клиента.
    pub fn enable_package_insert(&mut self) {
        self.package_insert = true;
    }

    /// Разрешает условный UPDATE из процедуры при ручной фиксации.
    /// Для INSERT и DELETE в той же процедуре нужны отдельные разрешения.
    pub fn enable_package_update(&mut self) {
        self.package_update = true;
    }

    /// Разрешает условный DELETE из процедуры при ручной фиксации.
    /// Флаги INSERT и UPDATE при этом не меняются.
    pub fn enable_package_delete(&mut self) {
        self.package_delete = true;
    }

    /// Состояние SYS.DBMS_OUTPUT сохраняется до DISABLE или закрытия сессии.
    pub fn dbms_output(&mut self) -> &mut DbmsOutput {
        &mut self.dbms_output
    }

    // При установке результата чтение каталога и изменение сессионных
    // ресурсов должны выполняться одновременно.
    pub(crate) fn package_resources(
        &mut self,
    ) -> (
        &crate::table_catalog::TableCatalog,
        &mut crate::table_catalog::PackageStates,
        &mut DbmsOutput,
    ) {
        (
            &self.instance.database.tables,
            &mut self.packages,
            &mut self.dbms_output,
        )
    }

    pub(super) fn writer_lock(&self) -> &std::sync::Mutex<storage::Writer> {
        &self.instance.database.storage.writer
    }

    #[cfg(any(test, feature = "journal-test"))]
    pub fn begin_journal_request(&mut self, request: u64) {
        self.request = Some((self.id.number(), request));
        *self.published.get_mut().unwrap() = None;
    }

    /// Только последняя публикация этого запроса в данной сессии.
    #[cfg(any(test, feature = "journal-test"))]
    pub fn journal_attempt(&self) -> Option<crate::journal_test::Attempt<'_>> {
        let probe = self.instance.database.probe.as_ref()?;
        let (tx, seq) = (*self.published.lock().unwrap())?;
        Some(probe.attempt(tx, seq).for_request(self.request))
    }

    /// Поддерживает ли база этой сессии колонки NUMBER(p,s) и DATE.
    pub fn typed_columns(&self) -> bool {
        self.instance.database.typed
    }

    pub(super) fn tables(&self) -> &crate::table_catalog::TableCatalog {
        &self.instance.database.tables
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn principal_id(&self) -> PrincipalId {
        self.principal
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn schema_id(&self) -> SchemaId {
        self.schema_id
    }

    pub fn current_schema(&self) -> &str {
        &self.schema
    }

    /// Выбор для новых имён без схемы. Планы, курсоры и транзакция сохраняются.
    pub fn set_current_schema(&mut self, name: &str) -> Result<(), Error> {
        let name = parser::ddl::identifier(name)?;
        self.schema_id = self.tables().schema(&name)?;
        self.schema = name;
        Ok(())
    }

    pub fn instance_id(&self) -> InstanceId {
        self.instance.id()
    }

    pub fn database_id(&self) -> DatabaseId {
        self.instance.database_id()
    }

    /// Новая попытка подготовки всегда отменяет все предыдущие, даже при ошибке SQL.
    pub fn prepare(&mut self, sql: &str) -> Result<StatementId, Error> {
        self.prepared.clear();
        self.prepare_additional(sql)
    }

    /// Сохраняет другие планы и их курсоры, в том числе при ошибке подготовки.
    pub fn prepare_additional(&mut self, sql: &str) -> Result<StatementId, Error> {
        self.add_plan(|session| parser::select::prepare(session, sql).map(StatementPlan::Select))
            .map(|(id, _)| id)
    }

    /// Добавляет SELECT, INSERT, UPDATE или DELETE, сохраняя прежние планы и курсоры.
    pub fn prepare_statement(&mut self, sql: &str) -> Result<(StatementId, StatementKind), Error> {
        self.add_plan(|session| parser::statement(session, sql, PrepareMode::Sql))
    }

    /// Добавляет обычный SQL или анонимный блок в общий реестр.
    pub fn prepare_with_output(
        &mut self,
        sql: &str,
    ) -> Result<(StatementId, StatementKind), Error> {
        self.add_plan(|session| parser::statement(session, sql, PrepareMode::WithOutput))
    }

    /// Добавляет проекции v7. Для них нужны describe_result, execute_result и fetch_result.
    pub fn prepare_v7(&mut self, sql: &str) -> Result<(StatementId, StatementKind), Error> {
        self.add_plan(|session| parser::dual::prepare(session, sql, PrepareMode::WithOutput))
    }

    /// Как prepare_v7, с параметром справа от сравнения DATE в табличном
    /// SELECT, UPDATE или DELETE. Режим действует только для этого плана.
    pub fn prepare_with_date_predicates(
        &mut self,
        sql: &str,
    ) -> Result<(StatementId, StatementKind), Error> {
        self.prepare_with_predicates(
            sql,
            PredicateOptions {
                date: true,
                number: false,
            },
        )
    }

    /// Как prepare_v7, с независимым разрешением параметров сравнения
    /// по DATE и NUMBER(p,s). Для NUMBER(p,s) вызывайте execute_parameters.
    pub fn prepare_with_predicates(
        &mut self,
        sql: &str,
        options: PredicateOptions,
    ) -> Result<(StatementId, StatementKind), Error> {
        self.add_plan(|session| {
            parser::dual::prepare(session, sql, PrepareMode::Predicates(options))
        })
    }

    /// Как prepare, но ограничивает запрос встроенными источниками для TCP v1–3.
    pub fn prepare_builtin(&mut self, sql: &str) -> Result<StatementId, Error> {
        self.prepared.clear();
        self.prepare_additional_builtin(sql)
    }

    /// Как prepare_additional, но не обращается к пользовательским таблицам.
    pub fn prepare_additional_builtin(&mut self, sql: &str) -> Result<StatementId, Error> {
        self.add_plan(|session| {
            parser::prepare_builtin(sql, session.user())
                .map(Plan::Builtin)
                .map(StatementPlan::Select)
        })
        .map(|(id, _)| id)
    }

    fn add_plan(
        &mut self,
        prepare: impl FnOnce(&Self) -> Result<StatementPlan, Error>,
    ) -> Result<(StatementId, StatementKind), Error> {
        if self.prepared.len() >= MAX_STATEMENTS {
            return Err(Error("STATEMENT_LIMIT"));
        }
        let plan = prepare(self)?;
        plan.describe_result()?;
        let kind = plan.kind();
        let id = StatementId(next_id(&LAST_ID)?);
        self.prepared.push(Prepared {
            id,
            plan,
            cursor: None,
        });
        Ok((id, kind))
    }

    /// Числовые ссылки извне разрешаются только в пределах текущей сессии.
    pub fn statement_id(&self, number: u64) -> Result<StatementId, Error> {
        self.prepared
            .iter()
            .find(|p| p.id.0 == number)
            .map(|p| p.id)
            .ok_or(NO_STATEMENT)
    }

    pub fn cursor_id(&self, number: u64) -> Result<CursorId, Error> {
        self.prepared
            .iter()
            .filter_map(|p| p.cursor.as_ref())
            .find(|r| r.id.0 == number)
            .map(|r| r.id)
            .ok_or(NO_CURSOR)
    }

    pub fn current_cursor(&self, id: StatementId) -> Option<CursorId> {
        self.prepared
            .iter()
            .find(|p| p.id == id)?
            .cursor
            .as_ref()
            .map(|r| r.id)
    }

    fn registered_plan(&self, id: StatementId) -> Result<&StatementPlan, Error> {
        self.prepared
            .iter()
            .find(|p| p.id == id)
            .map(|p| &p.plan)
            .ok_or(NO_STATEMENT)
    }

    /// Вид зарегистрированного плана без повторной подготовки SQL.
    pub fn statement_kind(&self, id: StatementId) -> Result<StatementKind, Error> {
        Ok(self.registered_plan(id)?.kind())
    }

    pub fn describe(&self, id: StatementId) -> Result<Description<'_>, Error> {
        let plan = self.registered_plan(id)?;
        let (table, action) = match plan {
            StatementPlan::Select(Plan::Join(query)) => {
                self.tables().check_pair(self, &query.tables)?;
                return plan.describe();
            }
            StatementPlan::Select(Plan::Table(query)) => (query.table.as_ref(), Privilege::Select),
            StatementPlan::Insert(table, _) => (table.as_ref(), Privilege::Insert),
            StatementPlan::Change(change) => change.target(),
            StatementPlan::Select(Plan::Builtin(_) | Plan::Dual(_) | Plan::Dictionary(_))
            | StatementPlan::Output(_) => return plan.describe(),
        };
        if !self.has_privilege(table, action)? {
            return Err(Error("ACCESS_DENIED"));
        }
        plan.describe()
    }

    /// Включает прежние проверки доступа для таблиц и соединений.
    pub fn describe_result(&self, id: StatementId) -> Result<ResultDescription<'_>, Error> {
        match self.registered_plan(id)? {
            StatementPlan::Select(Plan::Dual(plan)) => plan.describe(),
            _ => self.describe(id).map(Into::into),
        }
    }

    /// Для блока возвращает слоты в порядке describe().params, для SQL — None.
    pub fn output_params(&self, id: StatementId) -> Result<Option<&[OutputParam]>, Error> {
        Ok(match self.registered_plan(id)? {
            StatementPlan::Output(plan) => Some(plan.params()),
            _ => None,
        })
    }

    /// Выполняет только блок из реестра. Результат не открывает курсор.
    pub fn execute_output_prepared(
        &mut self,
        id: StatementId,
        binds: &[OutputBind],
    ) -> Result<Vec<Value>, Error> {
        self.execute_output_prepared_with(id, binds, &Execution::default())
    }

    /// Как execute_output_prepared, с проверкой отмены только в этом запуске.
    pub fn execute_output_prepared_with(
        &mut self,
        id: StatementId,
        binds: &[OutputBind],
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, Error> {
        let StatementPlan::Output(plan) = self.registered_plan(id)? else {
            return Err(Error("NOT_OUTPUT"));
        };
        let plan = Arc::clone(plan);
        self.execute_output_with(&plan, binds, execution)
    }

    /// Выполняет оператор из реестра. CAST в SELECT принимает текст или NULL.
    pub fn execute_prepared(
        &mut self,
        id: StatementId,
        values: &[Value],
    ) -> Result<Outcome, Error> {
        self.execute_prepared_with(id, values, &Execution::default())
    }

    /// Как execute_prepared, с проверкой отмены только в этом запуске.
    pub fn execute_prepared_with(
        &mut self,
        id: StatementId,
        values: &[Value],
        execution: &Execution<'_>,
    ) -> Result<Outcome, Error> {
        self.execute_bound(id, Binds::Legacy(values), execution)
    }

    /// В типизированной базе принимает числа с собственным масштабом.
    /// Результат SELECT читается через fetch_result.
    pub fn execute_parameters(
        &mut self,
        id: StatementId,
        values: &[Parameter],
    ) -> Result<Outcome, Error> {
        self.execute_parameters_with(id, values, &Execution::default())
    }

    /// Как execute_parameters, с проверкой отмены в текущем запуске.
    pub fn execute_parameters_with(
        &mut self,
        id: StatementId,
        values: &[Parameter],
        execution: &Execution<'_>,
    ) -> Result<Outcome, Error> {
        self.execute_bound(id, Binds::Typed(values), execution)
    }

    fn execute_bound(
        &mut self,
        id: StatementId,
        values: Binds<'_>,
        execution: &Execution<'_>,
    ) -> Result<Outcome, Error> {
        let index = self.begin_execute(id)?;
        execution.check(Checkpoint::Begin)?;
        if matches!(values, Binds::Typed(_)) && !self.typed_columns() {
            return Err(TYPE_MISMATCH);
        }
        match &self.prepared[index].plan {
            StatementPlan::Select(_) => {
                let mode = match values {
                    Binds::Legacy(_) => SelectMode::Legacy,
                    Binds::Typed(_) => SelectMode::Extended,
                };
                self.bound_select(index, values, mode, execution)
                    .map(Outcome::Cursor)
            }
            StatementPlan::Insert(table, insert) => {
                self.write_rows(
                    crate::table_catalog::Target::Plan(table),
                    Privilege::Insert,
                    execution,
                    |table, rows, _, next| rows.insert(table, &insert.bind(table, values)?, next),
                )?;
                Ok(Outcome::Affected(1))
            }
            StatementPlan::Change(plan) => self
                .apply_dml(plan, values, execution)
                .map(Outcome::Affected),
            StatementPlan::Output(_) => Err(Error("NOT_SQL")),
        }
    }

    /// Открывает SELECT для чтения через fetch_result. Привязки остаются Value.
    pub fn execute_result(&mut self, id: StatementId, values: &[Value]) -> Result<CursorId, Error> {
        self.execute_result_with(id, values, &Execution::default())
    }

    /// Как execute_result, с проверкой отмены до публикации курсора.
    pub fn execute_result_with(
        &mut self,
        id: StatementId,
        values: &[Value],
        execution: &Execution<'_>,
    ) -> Result<CursorId, Error> {
        let index = self.begin_execute(id)?;
        execution.check(Checkpoint::Begin)?;
        self.bound_select(
            index,
            Binds::Legacy(values),
            SelectMode::Extended,
            execution,
        )
    }

    fn bound_select(
        &mut self,
        index: usize,
        values: Binds<'_>,
        mode: SelectMode,
        execution: &Execution<'_>,
    ) -> Result<CursorId, Error> {
        let prepared = &self.prepared[index];
        let StatementPlan::Select(select) = &prepared.plan else {
            return Err(Error("NOT_SELECT"));
        };
        let id = prepared.id;
        if matches!(select, Plan::Dual(_)) && !matches!(mode, SelectMode::Extended) {
            return Err(TYPE_MISMATCH);
        }
        let types = match select {
            Plan::Builtin(statement) => statement.bind_types.as_slice(),
            Plan::Dual(plan) => &plan.bind_types,
            Plan::Table(plan) => &plan.bind_types,
            Plan::Join(plan) => &plan.bind_types,
            Plan::Dictionary(_) => &[],
        };
        let numbers = values.select_numbers(self.describe_result(id)?.params.len(), types)?;
        self.run_select(
            index,
            Inputs {
                numbers: &numbers,
                typed: values,
            },
            mode,
            execution,
        )
        .map(|(cursor, _)| cursor)
    }

    /// Ошибка привязки или вычисления оставляет план для повтора, но закрывает курсор.
    pub fn execute(&mut self, id: StatementId, values: &[i64]) -> Result<CursorId, Error> {
        self.execute_with(id, values, &Execution::default())
    }

    /// Как execute, с проверкой отмены только в этом запуске.
    pub fn execute_with(
        &mut self,
        id: StatementId,
        values: &[i64],
        execution: &Execution<'_>,
    ) -> Result<CursorId, Error> {
        let index = self.begin_execute(id)?;
        execution.check(Checkpoint::Begin)?;
        self.run_select(index, values.into(), SelectMode::Legacy, execution)
            .map(|(cursor, _)| cursor)
    }

    /// Выполняет подготовленный SELECT и возвращает его курсор и план со счётчиками.
    pub fn analyze(
        &mut self,
        id: StatementId,
        values: &[i64],
    ) -> Result<(CursorId, Vec<crate::PlanNode>), Error> {
        self.analyze_with_access(id, values, AccessPath::Auto)
    }

    /// Задаёт способ чтения для одного запуска без изменения подготовленного плана.
    pub fn analyze_with_access(
        &mut self,
        id: StatementId,
        values: &[i64],
        access: AccessPath,
    ) -> Result<(CursorId, Vec<crate::PlanNode>), Error> {
        let index = self.begin_execute(id)?;
        access.check(&self.prepared[index].plan)?;
        self.run_select(
            index,
            values.into(),
            SelectMode::Analyze(access, JoinOptions::default()),
            &Execution::default(),
        )
    }

    /// Выбирает порядок и метод соединения только на время этого запуска.
    pub fn analyze_with_join(
        &mut self,
        id: StatementId,
        values: &[i64],
        options: JoinOptions,
    ) -> Result<(CursorId, Vec<crate::PlanNode>), Error> {
        self.analyze_join_with(id, values, options, &Execution::default())
    }

    /// Анализ выбранного соединения с отменой в пределах этого выполнения.
    pub fn analyze_join_with(
        &mut self,
        id: StatementId,
        values: &[i64],
        options: JoinOptions,
        execution: &Execution<'_>,
    ) -> Result<(CursorId, Vec<crate::PlanNode>), Error> {
        let index = self.begin_execute(id)?;
        if !matches!(
            self.prepared[index].plan,
            StatementPlan::Select(Plan::Join(_))
        ) {
            return Err(Error("NO_JOIN"));
        }
        self.run_select(
            index,
            values.into(),
            SelectMode::Analyze(AccessPath::Auto, options),
            execution,
        )
    }

    fn begin_execute(&mut self, id: StatementId) -> Result<usize, Error> {
        let index = self
            .prepared
            .iter()
            .position(|p| p.id == id)
            .ok_or(NO_STATEMENT)?;
        self.prepared[index].cursor = None;
        Ok(index)
    }

    fn run_select(
        &mut self,
        index: usize,
        inputs: Inputs<'_>,
        mode: SelectMode,
        execution: &Execution<'_>,
    ) -> Result<(CursorId, Vec<crate::PlanNode>), Error> {
        let StatementPlan::Select(select) = &self.prepared[index].plan else {
            return Err(Error("NOT_SELECT"));
        };
        let analyze = match mode {
            SelectMode::Analyze(access, options) => Some((access, options)),
            _ => None,
        };
        let remaining = self.result_budget();
        let (cursor, bytes, report) = if let Plan::Dual(plan) = select {
            if !matches!(mode, SelectMode::Extended) {
                return Err(TYPE_MISMATCH);
            }
            let desc = plan.describe()?;
            let row = plan.row(inputs, remaining)?;
            let (rows, bytes) = ResultRows::open(vec![row], &desc, remaining)?;
            (RunCursor::Extended(rows), bytes, Vec::new())
        } else {
            let (cursor, bytes, report) =
                self.select_result(select, inputs, analyze, remaining, execution)?;
            let (cursor, bytes) = match (mode, select, cursor) {
                (SelectMode::Extended, Plan::Builtin(_), ResultCursor::Materialized(cursor)) => {
                    let rows = cursor.rows.map(convert).collect();
                    let (rows, bytes) =
                        ResultRows::open(rows, &select.describe()?.into(), remaining)?;
                    (RunCursor::Extended(rows), bytes)
                }
                (SelectMode::Extended, _, cursor) => (RunCursor::Converted(cursor), bytes),
                (_, _, cursor) => (RunCursor::Legacy(cursor), bytes),
            };
            (cursor, bytes, report)
        };
        execution.check(Checkpoint::Publish)?;
        let id = CursorId(next_id(&LAST_ID)?);
        self.prepared[index].cursor = Some(Run { id, cursor, bytes });
        Ok((id, report))
    }

    // result_budget уже учитывает клиентские курсоры. Вычитаем только
    // ещё открытые выборки текущего вызова, в том числе во внешних кадрах.
    pub(crate) fn open_inner<'p>(
        &self,
        select: &'p Plan,
        values: &[i64],
        held: usize,
        execution: &Execution<'_>,
    ) -> Result<InnerCursor<'p>, Error> {
        let remaining = self
            .result_budget()
            .checked_sub(held)
            .ok_or(Error("RESULT_LIMIT"))?;
        let (cursor, bytes, _) =
            self.select_result(select, values.into(), None, remaining, execution)?;
        Ok(InnerCursor {
            cursor,
            desc: select.describe()?,
            bytes,
        })
    }

    pub(crate) fn select_into(
        &self,
        select: &Plan,
        values: &[i64],
        held: usize,
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, Error> {
        let mut inner = self.open_inner(select, values, held, execution)?;
        let mut rows = inner.cursor.fetch(&inner.desc, 2)?.into_iter();
        let row = rows.next().ok_or(Error("NO_DATA_FOUND"))?;
        if rows.next().is_some() {
            return Err(Error("TOO_MANY_ROWS"));
        }
        Ok(row)
    }

    fn result_budget(&self) -> usize {
        let used: usize = self
            .prepared
            .iter()
            .filter_map(|p| p.cursor.as_ref())
            .map(|r| r.bytes)
            .sum();
        MAX_RESULTS - used
    }

    fn select_result(
        &self,
        select: &Plan,
        inputs: Inputs<'_>,
        analyze: Option<(AccessPath, JoinOptions)>,
        remaining: usize,
        execution: &Execution<'_>,
    ) -> Result<(ResultCursor, usize, Vec<crate::PlanNode>), Error> {
        let desc = select.describe()?;
        let values = inputs.numbers;
        let mut report = Vec::new();
        let (cursor, bytes) = match select {
            Plan::Builtin(statement) => {
                if inputs.typed.len() == 0
                    && statement
                        .bind_types
                        .iter()
                        .any(|ty| matches!(ty, ColumnType::Varchar2(_)))
                {
                    return Err(if inputs.numbers.len() == statement.params.len() {
                        TYPE_MISMATCH
                    } else {
                        Error("BIND_COUNT")
                    });
                }
                let mut plan = statement.physical();
                let cursor = plan.execute(inputs, remaining, execution)?;
                if analyze.is_some() {
                    report = plan.report();
                }
                let bytes = result_bytes(&cursor);
                (ResultCursor::Materialized(cursor), bytes)
            }
            Plan::Dual(_) => return Err(TYPE_MISMATCH),
            Plan::Dictionary(query) => {
                let mut plan = query.dictionary(self, execution)?;
                let (cursor, bytes) = plan.execute(values, remaining, execution)?;
                desc.check_rows(cursor.rows.as_slice())?;
                if analyze.is_some() {
                    report = plan.report();
                }
                (ResultCursor::Materialized(cursor), bytes)
            }
            Plan::Join(query) => {
                let options = analyze.map(|(_, join)| join).unwrap_or_default();
                let (mut plan, snapshots) = query.read(self, inputs, options, execution)?;
                let (cursor, bytes) = plan.execute(snapshots, remaining, execution)?;
                if analyze.is_some() {
                    report = plan.report();
                }
                (cursor, bytes)
            }
            Plan::Table(query) => {
                let (mut plan, snapshot, rhs) = query.read(
                    self,
                    inputs,
                    analyze.map_or(AccessPath::Auto, |(access, _)| access),
                    execution,
                )?;
                let (cursor, bytes) = plan.execute(snapshot, rhs, remaining, execution)?;
                if analyze.is_some() {
                    report = plan.report();
                }
                (cursor, bytes)
            }
        };
        if bytes > remaining {
            return Err(Error("RESULT_LIMIT"));
        }
        Ok((cursor, bytes, report))
    }

    fn active_cursor(&mut self, id: CursorId) -> Result<(&StatementPlan, &mut RunCursor), Error> {
        let (plan, run) = self
            .prepared
            .iter_mut()
            .filter_map(|p| Some((&p.plan, p.cursor.as_mut()?)))
            .find(|(_, run)| run.id == id)
            .ok_or(NO_CURSOR)?;
        Ok((plan, &mut run.cursor))
    }

    pub fn fetch(&mut self, id: CursorId, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        let (plan, cursor) = self.active_cursor(id)?;
        let RunCursor::Legacy(cursor) = cursor else {
            return Err(TYPE_MISMATCH);
        };
        cursor.fetch(&plan.describe()?, limit)
    }

    /// Описание открытого результата, включая EOF. Как и fetch_result, использует
    /// план снимка, даже если после открытия таблицу удалили.
    pub fn describe_cursor_result(&mut self, id: CursorId) -> Result<ResultDescription<'_>, Error> {
        let (plan, cursor) = self.active_cursor(id)?;
        if matches!(cursor, RunCursor::Legacy(_)) {
            return Err(TYPE_MISMATCH);
        }
        plan.describe_result()
    }

    /// Читает только запуски execute_result. Ошибка не сдвигает курсор.
    pub fn fetch_result(
        &mut self,
        id: CursorId,
        limit: usize,
    ) -> Result<Vec<Vec<ResultValue>>, Error> {
        let (plan, cursor) = self.active_cursor(id)?;
        match cursor {
            RunCursor::Legacy(_) => Err(TYPE_MISMATCH),
            RunCursor::Extended(rows) => rows.fetch(&plan.describe_result()?, limit),
            RunCursor::Converted(cursor) => Ok(cursor
                .fetch(&plan.describe()?, limit)?
                .into_iter()
                .map(convert)
                .collect()),
        }
    }

    /// Возвращает true только для текущего курсора. План остаётся доступным.
    pub fn close_cursor(&mut self, id: CursorId) -> bool {
        self.prepared
            .iter_mut()
            .any(|p| p.cursor.take_if(|run| run.id == id).is_some())
    }

    /// Освобождает оператор вместе с курсором. Чужой или устаревший ID игнорируется.
    pub fn release_stmt(&mut self, id: StatementId) -> bool {
        if let Some(index) = self.prepared.iter().position(|p| p.id == id) {
            self.prepared.swap_remove(index);
            true
        } else {
            false
        }
    }
}

// До появления таблиц проверяем контракт чтения на неизменяемых данных.
// Снимок заимствует строки конкретного источника. Каждый scan получает свою позицию.
#[cfg(test)]
mod fixture {
    use super::{Database, Value};
    use std::collections::HashMap;

    pub(super) type Catalog = HashMap<&'static str, Vec<Vec<Value>>>;

    pub(super) struct Snapshot<'a>(&'a [Vec<Value>]);

    impl<'a> Snapshot<'a> {
        pub(super) fn scan(&self) -> impl Iterator<Item = &'a [Value]> {
            self.0.iter().map(Vec::as_slice)
        }
    }

    impl Database {
        pub(super) fn with_rows(numbers: &[i64]) -> Self {
            let mut db = Self::new().unwrap();
            let rows = numbers.iter().map(|&n| vec![Value::Number(n)]).collect();
            db.catalog.insert("CHECK_ROWS", rows);
            db.catalog.insert("EMPTY", vec![]);
            db
        }

        pub(super) fn snapshot(&self, name: &str) -> Option<Snapshot<'_>> {
            self.catalog.get(name).map(|rows| Snapshot(rows))
        }
    }
}

#[cfg(test)]
mod combined_paths;
#[cfg(test)]
mod date_predicates;
#[cfg(test)]
mod number_predicates;
#[cfg(test)]
mod package_cursor_pins;
#[cfg(test)]
mod storage_profiles;

#[cfg(test)]
mod tests {
    use super::*;
    use Value::Number;

    #[test]
    fn catalog_and_instance_lifetime() {
        let db = Database::with_rows(&[11, 12]);
        let db_id = db.id();
        let x = Instance::new(db).unwrap();
        let weak = Arc::downgrade(&x);
        let y = Instance::new(Database::with_rows(&[91])).unwrap();
        let a = x.open_session().unwrap();
        let mut b = x.open_session().unwrap();
        let c = y.open_session().unwrap();
        assert_eq!(a.database_id(), db_id);
        assert_eq!(a.database_id(), b.database_id());
        assert_eq!(a.instance_id(), x.id());
        assert_eq!(a.instance_id(), b.instance_id());
        assert_ne!(a.id(), b.id());
        assert_ne!(a.instance_id(), c.instance_id());
        assert_ne!(a.database_id(), c.database_id());
        assert!(std::ptr::eq(
            &a.instance.database.catalog,
            &b.instance.database.catalog
        ));
        {
            let snapshot = a.instance.database.snapshot("CHECK_ROWS").unwrap();
            let mut first = snapshot.scan();
            let mut second = snapshot.scan();
            assert_eq!(first.next().unwrap(), &[Number(11)]);
            assert_eq!(first.next().unwrap(), &[Number(12)]);
            assert_eq!(second.next().unwrap(), &[Number(11)]);
            assert_eq!(first.next(), None);
            assert_eq!(second.next().unwrap(), &[Number(12)]);
            assert_eq!(second.next(), None);
            assert_eq!(
                a.instance.database.snapshot("EMPTY").unwrap().scan().next(),
                None
            );
            assert!(a.instance.database.snapshot("MISSING").is_none());
        }
        let stmt = b.prepare("select 1 from dual").unwrap();
        let cursor = b.execute(stmt, &[]).unwrap();
        drop(x);
        drop(a);
        assert!(weak.upgrade().is_some());
        assert_eq!(
            b.instance
                .database
                .snapshot("CHECK_ROWS")
                .unwrap()
                .scan()
                .count(),
            2
        );
        assert_eq!(b.fetch(cursor, 1).unwrap(), [[Number(1)]]);
        assert!(b.close_cursor(cursor));
        assert!(b.prepared[0].cursor.is_none());
        b.execute(stmt, &[]).unwrap();
        assert!(b.release_stmt(stmt));
        assert!(b.prepared.is_empty());
        drop(b);
        assert!(weak.upgrade().is_none());
        let snapshot = c.instance.database.snapshot("CHECK_ROWS").unwrap();
        let mut rows = snapshot.scan();
        assert_eq!(rows.next().unwrap(), &[Number(91)]);
        assert_eq!(rows.next(), None);
    }

    #[test]
    fn additional_results_reserve_and_release_session_memory() {
        let instance = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        let branch = format!("select {}1 from dual", "1,".repeat(15));
        let sql = vec![branch; 1000].join(" union all ");
        let mut runs = Vec::new();
        let mut rejected = None;
        for _ in 0..MAX_STATEMENTS {
            let id = s.prepare_additional(&sql).unwrap();
            match s.execute(id, &[]) {
                Ok(cursor) => runs.push(cursor),
                Err(e) => {
                    assert_eq!(e.code(), "RESULT_LIMIT");
                    rejected = Some(id);
                    break;
                }
            }
        }
        let id = rejected.unwrap();
        assert!(s.current_cursor(id).is_none());
        assert_eq!(s.fetch(runs[0], 1).unwrap().len(), 1);
        assert!(s.close_cursor(runs[0]));
        s.execute(id, &[]).unwrap();
        assert!(s.prepare("select from").is_err());
        assert!(s.prepared.is_empty());
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn exact_values_leave_the_legacy_cursor_budget_unchanged() {
        assert_eq!(size_of::<crate::exact::ExactCell>(), 24);
        assert_eq!(size_of::<Value>(), 24);
        assert_eq!(size_of::<crate::ResultValue>(), 32);
        assert_eq!(MAX_RESULTS, 2 << 20);

        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        // 512 строк по 4096 байт с учётом Vec и четырёх ячеек.
        // В последней строке оставляем 218 байт для соседнего курсора.
        s.execute_ddl(
            "create table t(id number primary key, n number, x varchar2(4000), z number)",
        )
        .unwrap();
        for id in 1..=512 {
            let len = if id == 512 { 3758 } else { 3976 };
            s.execute_insert(
                "insert into t values (:id,7,:x,null)",
                &[Number(id), Value::Text("x".repeat(len))],
            )
            .unwrap();
        }
        let (table, _) = s.prepare_v7("select id,n,x,z from t order by id").unwrap();
        let other = s.execute_result(table, &[]).unwrap();
        assert_eq!(s.result_budget(), 218);

        let (query, _) = s
            .prepare_v7(
                "select 7 as id, cast(-12.305 as number(5,2)) as n, \
                 to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') as d, \
                 cast(null as number(5,2)) as xn, cast(null as date) as xd, \
                 cast(:p as varchar2(8)) as label from dual",
            )
            .unwrap();
        for text in ["a", "ab"] {
            let cursor = s
                .execute_result(query, &[Value::Text(text.into())])
                .unwrap();
            assert_eq!(s.result_budget(), 2 - text.len());
            assert_eq!(s.fetch_result(cursor, 1).unwrap().len(), 1);
            assert!(s.fetch_result(cursor, 1).unwrap().is_empty());
            assert_eq!(s.result_budget(), 2 - text.len());
        }
        let err = s
            .execute_result(query, &[Value::Text("abc".into())])
            .unwrap_err();
        assert_eq!(err.code(), "RESULT_LIMIT");
        assert_eq!(s.current_cursor(query), None);
        assert_eq!(s.result_budget(), 218);
        assert_eq!(s.fetch_result(other, 512).unwrap().len(), 512);
        assert!(s.close_cursor(other));
        assert_eq!(s.result_budget(), MAX_RESULTS);
    }

    #[test]
    fn sparse_projection_only_reserves_its_result() {
        let db = Database::new().unwrap();
        let instance = Instance::new(db).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table t (n number)").unwrap();
        let Plan::Table(plan) =
            parser::select::prepare(&s, "select n from t where n = :x").unwrap()
        else {
            panic!()
        };
        for i in 0..5000 {
            s.execute_insert("insert into t values (:n)", &[Number(i)])
                .unwrap();
        }
        let desc = plan.result.describe(&plan.params).unwrap();
        for access in [AccessPath::TableScan, AccessPath::IndexRange] {
            let execute = |n, budget| {
                let execution = Execution::default();
                let (mut physical, snapshot, rhs) =
                    plan.read(&s, [n].as_slice().into(), access, &execution)?;
                physical.execute(snapshot, rhs, budget, &execution)
            };
            let (mut empty, reserved) = execute(-1, 0).unwrap();
            assert_eq!(reserved, 0);
            assert!(empty.fetch(&desc, 1).unwrap().is_empty());
            let bytes = size_of::<Vec<Value>>() + size_of::<Value>();
            let (mut one, reserved) = execute(4999, bytes).unwrap();
            assert_eq!(reserved, bytes);
            assert_eq!(one.fetch(&desc, 1).unwrap(), [[Number(4999)]]);
            assert_eq!(
                execute(4999, bytes - 1).err().unwrap().code(),
                "RESULT_LIMIT"
            );
        }
    }

    #[test]
    fn cancelled_pair_sort_never_publishes_a_partial_cursor() {
        use std::cell::Cell;
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        for name in ["a", "b"] {
            s.execute_ddl(&format!(
                "create table {name}(id number primary key,k number)"
            ))
            .unwrap();
        }
        for i in 0..=crate::execution::BATCH {
            s.execute_insert("insert into a values(:id,1)", &[Value::Number(i as i64)])
                .unwrap();
        }
        let id = s
            .prepare("select a.id from a left join b on a.k=b.k")
            .unwrap();
        let StatementPlan::Select(Plan::Join(plan)) = &mut s.prepared[0].plan else {
            panic!()
        };
        plan.order.push((
            0,
            crate::Order {
                column: 0,
                descending: true,
            },
        ));
        let options = JoinOptions {
            method: crate::JoinMethod::NestedLoops(crate::JoinSide::Left),
            memory_limit: 0,
        };
        for (point, occurrence, disconnect) in [
            (Checkpoint::Sort, 1, false),
            (Checkpoint::Sort, 2, false),
            (Checkpoint::Sort, 2, true),
            (Checkpoint::Publish, 1, false),
        ] {
            let hits = Cell::new(0);
            let stop = |p| {
                if p == point {
                    hits.set(hits.get() + 1);
                }
                !disconnect && hits.get() == occurrence
            };
            let lost = || disconnect && hits.get() == occurrence;
            let e = Execution::new(&stop, &lost);
            assert!(matches!(
                s.analyze_join_with(id, &[], options, &e),
                Err(Error("CANCELLED"))
            ));
            assert_eq!(hits.get(), occurrence);
            assert!(s.current_cursor(id).is_none());
            let (cursor, _) = s.analyze_with_join(id, &[], options).unwrap();
            let rows = s.fetch(cursor, 1024).unwrap();
            assert_eq!(rows.len(), crate::execution::BATCH + 1);
            for (i, row) in rows.iter().rev().enumerate() {
                assert!(row[0] == Value::Number(i as i64));
            }
        }
    }

    #[test]
    fn cancel_during_filtered_merge_does_not_publish_a_cursor() {
        use std::cell::Cell;
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        // Обходы двух входов короче BATCH, произведение длиннее.
        for name in ["a", "b"] {
            s.execute_ddl(&format!(
                "create table {name}(id number primary key,k number)"
            ))
            .unwrap();
            for id in 0..20 {
                s.execute_insert(
                    &format!("insert into {name} values(:id,1)"),
                    &[Value::Number(id)],
                )
                .unwrap();
            }
        }
        let id = s
            .prepare("select a.id from a left join b on a.k=b.k")
            .unwrap();
        let options = JoinOptions {
            method: crate::JoinMethod::Merge,
            ..JoinOptions::default()
        };
        for (point, disconnect, keep) in [
            (Checkpoint::Scan, false, false),
            (Checkpoint::Scan, true, false),
            (Checkpoint::Sort, false, true),
            (Checkpoint::Sort, true, true),
            (Checkpoint::Publish, false, false),
            (Checkpoint::Publish, true, true),
        ] {
            let StatementPlan::Select(Plan::Join(plan)) = &mut s.prepared[0].plan else {
                panic!()
            };
            plan.filter = Some(crate::select::join::NullFilter {
                column: (1, 0),
                is_null: !keep,
            });
            plan.order = vec![(
                0,
                crate::Order {
                    column: 0,
                    descending: false,
                },
            )];
            let merging = Cell::new(false);
            let reached = Cell::new(false);
            let stop = |p| {
                if p == Checkpoint::Merge {
                    merging.set(true);
                }
                if merging.get() && p == point {
                    reached.set(true);
                }
                !disconnect && reached.get()
            };
            let lost = || disconnect && reached.get();
            let e = Execution::new(&stop, &lost);
            assert!(matches!(
                s.analyze_join_with(id, &[], options, &e),
                Err(Error("CANCELLED"))
            ));
            assert!(reached.get() && s.current_cursor(id).is_none());
            let (cursor, _) = s.analyze_with_join(id, &[], options).unwrap();
            let rows = s.fetch(cursor, 1024).unwrap();
            assert_eq!(rows.len(), if keep { 400 } else { 0 });
            for (i, row) in rows.iter().enumerate() {
                assert!(row[0] == Value::Number((i / 20) as i64));
            }
        }
    }

    #[test]
    fn malformed_plan_does_not_publish_or_advance_a_neighbor() {
        fn resize<T: Clone>(values: &mut Vec<T>, grow: bool) {
            if grow {
                values.push(values[0].clone());
            } else {
                values.pop();
            }
        }

        let instance = Instance::new(Database::new().unwrap()).unwrap();
        for grow in [false, true] {
            for field in 0..4 {
                let mut s = instance.open_session().unwrap();
                let id = s
                    .prepare("select 1/0 from dual union all select 2 from dual")
                    .unwrap();
                let other = s.prepare_additional("select 3 from dual").unwrap();
                let neighbor = s.execute(other, &[]).unwrap();
                let StatementPlan::Select(Plan::Builtin(plan)) = &mut s.prepared[0].plan else {
                    panic!()
                };
                match field {
                    0 => resize(&mut plan.result.names, grow),
                    1 => resize(&mut plan.result.types, grow),
                    2 => resize(&mut plan.result.descriptors, grow),
                    _ => {
                        let crate::Branch::Project(items) = &mut plan.branches[1].1 else {
                            panic!()
                        };
                        if grow {
                            items.push(crate::Projection::Text("x".into()));
                        } else {
                            items.pop();
                        }
                    }
                }
                if field < 3 {
                    assert_eq!(s.describe(id).unwrap_err().code(), "INVALID_PLAN");
                }
                // До вычисления даже первой ячейки (иначе DIVISION_BY_ZERO).
                assert_eq!(
                    s.execute_result(id, &[]).unwrap_err().code(),
                    "INVALID_PLAN"
                );
                assert_eq!(s.execute(id, &[]).unwrap_err().code(), "INVALID_PLAN");
                assert!(s.current_cursor(id).is_none());
                assert_eq!(s.fetch(neighbor, 1).unwrap(), [[Number(3)]]);
            }
        }
    }

    #[test]
    fn ids_do_not_wrap() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&counter), Ok(u64::MAX));
        for _ in 0..2 {
            assert_eq!(next_id(&counter).unwrap_err().code(), "ID_EXHAUSTED");
        }
    }
}
