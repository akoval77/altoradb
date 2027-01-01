#ifndef ALTORA_CLIENT_H
#define ALTORA_CLIENT_H
#include <stdint.h>
typedef struct AltoraConnection AltoraConnection;
typedef struct AltoraClient AltoraClient;
enum { ALTORA_SELECT=1, ALTORA_INSERT=2, ALTORA_UPDATE=3, ALTORA_DELETE=4, ALTORA_BLOCK=5 };
enum { ALTORA_IN=1, ALTORA_OUT=2, ALTORA_IN_OUT=3 };
enum { ALTORA_INTEGER=1, ALTORA_TEXT=2, ALTORA_DECIMAL=3, ALTORA_DATE=4 };
typedef struct {
    uint8_t tag, nullability, precision, scale;
    uint32_t wire_bytes;
} AltoraColumn;
typedef struct {
    AltoraColumn result[32];
    uint32_t ncols, nparams;
    char columns[32][31], params[32][31];
    uint32_t column_bytes[32]; // 0 for non-text, otherwise max VARCHAR2 bytes in UTF-8
    uint32_t kind, direction[32], param_bytes[32]; // only blocks describe parameter widths
} AltoraMeta;
typedef struct {
    int64_t number;
    const unsigned char *text; // UTF-8 without terminator, NULL for numbers and NULL cells
    uint32_t bytes;
    int is_null;
    const unsigned char *exact; // wire decimal or DATE on fetch, see scalar input formats below
} AltoraCell;
typedef struct {
    uint32_t direction, capacity; // output bytes, ignored for IN
    AltoraCell value; // input for IN/IN OUT, replaced on success for OUT/IN OUT
} AltoraBind;
// Nonzero port only for an explicit valid decimal ALTORA_OCI_TEST_PORT.
uint16_t altora_port(void);
// Stable numeric identifiers shared by the DLL trace and its reader.
// Only codes starting at AR_SYNTAX may be accepted from a server reply.
typedef enum {
    AR_OK=0, AR_INVALID_HANDLE=1, AR_BAD_STATE=2, AR_UNSUPPORTED=3, AR_MEMORY=4,
    AR_OUT=5, AR_POSITION=6, AR_DATA=7, AR_MODE=8, AR_TYPE=9, AR_SIZE=10,
    AR_HANDLE_MISMATCH=11, AR_INPUT=12, AR_WSA=13, AR_CONNECT=14, AR_CLOSED=15,
    AR_TRANSPORT=16, AR_PROTOCOL=17, AR_VERSION=18, AR_METADATA=19, AR_REJECTED=20,
    AR_SYNTAX=21, AR_EXPECTED_DUAL=22, AR_UNKNOWN_NAME=23, AR_SQL_LENGTH=24,
    AR_NAME_LENGTH=25, AR_ORDER_POSITION=26, AR_BRANCH_LIMIT=27, AR_COLUMN_LIMIT=28,
    AR_COLUMN_COUNT=29, AR_PARAM_LIMIT=30, AR_NESTING_LIMIT=31, AR_NUMERIC_OVERFLOW=32,
    AR_DIVISION_BY_ZERO=33, AR_FRACTIONAL_RESULT=34, AR_INVALID_PLAN=35, AR_BIND_COUNT=36,
    AR_FETCH_LIMIT=37, AR_FRAME_SIZE=38, AR_BAD_REQUEST=39, AR_ALREADY_OPEN=40,
    AR_BAD_VERSION=41, AR_HANDSHAKE_REQUIRED=42, AR_BAD_ENCODING=43, AR_NO_STATEMENT=44,
    AR_NO_CURSOR=45, AR_UNKNOWN_OPCODE=46, AR_TYPE_MISMATCH=47, AR_STRING_LENGTH=48,
    AR_STATEMENT_LIMIT=49, AR_RESULT_LIMIT=50, AR_BAD_REQUEST_ID=51, AR_CANCELLED=52,
    AR_NO_ENTROPY=53, AR_ID_EXHAUSTED=54, AR_BIND_DIRECTION=55, AR_OUT_CAPACITY=56,
    AR_ORU_10027=57, AR_ORU_10028=58, AR_ACTION_LIMIT=59, AR_OUTPUT_LIMIT=60, AR_NO_TABLE=61,
    AR_ARRAY_INDEX=62, AR_INVALID_NUMLINES=63,
    AR_DUPLICATE_KEY=64, AR_STALE_TABLE=65, AR_TABLE_EXISTS=66, AR_NOT_NULL=67,
    AR_NO_SAVEPOINT=68, AR_SAVEPOINT_LIMIT=69, AR_WRITE_BUSY=70, AR_DEADLOCK=71,
    AR_NO_REQUEST=72, AR_DUPLICATE_COLUMN=73, AR_MULTIPLE_PRIMARY_KEYS=74,
    AR_BUILTIN_TABLE=75, AR_NO_SCHEMA=76, AR_ACCESS_DENIED=77,
    AR_DECIMAL_PRECISION=78, AR_DECIMAL_SCALE=79, AR_INVALID_DATE=80
} AltoraReason;
const char *altora_reason(AltoraReason reason);
// Serialize calls on a connection and its statements, with two exceptions:
// altora_break_snapshot and altora_break_send run concurrently with v6-v11 E.
// Call both without taking the main channel lock. Keep the same connection
// alive from before snapshot until send returns. Do not disconnect it in between.
// After a successful snapshot, call send once on that connection. It uses a
// separate socket and wipes the snapshot. Never retain or log a snapshot.
typedef struct {
    uint64_t request,session;
    uint16_t port;
    unsigned char secret[16];
} AltoraBreak;
AltoraReason altora_break_snapshot(AltoraConnection *connection,AltoraBreak *copy);
// Outside registry, confirm completion of the snapshotted send before K.
AltoraReason altora_break_send(AltoraConnection *source,AltoraBreak *copy);
// Explicit DLL unload: discard control data without calling Winsock under loader lock.
void altora_forget_control(AltoraConnection *connection);
// Explicit v3 session. Disconnect consumes the connection, even on error.
// Close each statement exactly once, before or after disconnect.
AltoraReason altora_connect(AltoraConnection **out,uint16_t port);
// Explicit v6 session for SELECT, DML, DDL, transactions and blocks. No version fallback.
AltoraReason altora_connect_v6(AltoraConnection **out,uint16_t port);
// v7 adds result descriptors, exact decimals and dates. Input types are unchanged.
AltoraReason altora_connect_v7(AltoraConnection **out,uint16_t port);
// v8 requires a typed database. Result and input formats are the same as in v7.
AltoraReason altora_connect_v8(AltoraConnection **out,uint16_t port);
// v9 adds DATE inputs on INSERT and UPDATE in a typed database.
AltoraReason altora_connect_v9(AltoraConnection **out,uint16_t port);
// v10 adds exact NUMBER inputs on scalar plans in a typed database.
AltoraReason altora_connect_v10(AltoraConnection **out,uint16_t port);
enum { ALTORA_DATE_FILTER=0x200, ALTORA_NUMBER_FILTER=0x400 };
// Request exactly the selected v11 bits, including zero. No version fallback.
AltoraReason altora_connect_v11_extensions(AltoraConnection **out,uint16_t port,uint32_t extensions);
// Original v11 entry point retains the DATE-only default.
AltoraReason altora_connect_v11(AltoraConnection **out,uint16_t port);
// Scalar input metadata carries names only. The server checks each target type.
static inline int altora_date_input_enabled(uint8_t version,uint32_t extensions,uint32_t kind) {
    if (kind==ALTORA_INSERT || kind==ALTORA_UPDATE) return version>=9;
    return version==11 && (extensions&ALTORA_DATE_FILTER) && (kind==ALTORA_SELECT || kind==ALTORA_DELETE);
}
static inline int altora_date_input(uint8_t version,uint32_t kind) {
    return altora_date_input_enabled(version,ALTORA_DATE_FILTER,kind);
}
// v6-v11. Send one SQL command directly, without a plan. Never retry a lost reply.
AltoraReason altora_ddl(AltoraConnection *connection,const unsigned char *sql,uint32_t bytes);
AltoraReason altora_transaction(AltoraConnection *connection,const unsigned char *sql,uint32_t bytes);
AltoraReason altora_prepare_on(AltoraClient **out,AltoraConnection *connection,
                               const unsigned char *sql,uint32_t bytes,AltoraMeta *meta);
AltoraReason altora_close_cursor(AltoraClient *client);
// Stop I/O immediately. The caller still owns the connection and statements.
void altora_abort(AltoraConnection *connection);
AltoraReason altora_disconnect(AltoraConnection *connection);
// Existing API: each prepare creates a private v2 session until altora_close.
// The legacy prepare function accepts only numeric results.
AltoraReason altora_prepare_typed(AltoraClient **out,uint16_t port,const unsigned char *sql,uint32_t bytes,AltoraMeta *meta);
AltoraReason altora_prepare(AltoraClient **out,uint16_t port,const unsigned char *sql,uint32_t bytes,AltoraMeta *meta);
AltoraReason altora_execute(AltoraClient *client,const int64_t *values,uint32_t count);
// v6-v11 SELECT. Cells follow metadata order, with the same text rules as DML.
// For a v10/v11 NUMBER on SELECT or DML set exact to 20 bytes (signed LE i128
// coefficient, at most 38 digits, then signed LE i32 scale) and bytes to 20.
// v11 with ALTORA_DATE_FILTER accepts DATE in filters, with the same encoding as DML.
// Only the target cursor is retired on a count or cell validation error.
AltoraReason altora_execute_select(AltoraClient *client,const AltoraCell *values,uint32_t count);
// v6-v11 INSERT/UPDATE/DELETE. Inputs in metadata order, empty text maps to NULL.
// Text is UTF-8 without NUL, at most 4000 bytes. Only success updates affected.
// For a v9-v11 DATE set exact to seven wire bytes (LE year, month, day, hour,
// minute, second) and bytes to 7. For NULL set is_null. Zero unused fields.
AltoraReason altora_execute_dml(AltoraClient *client,const AltoraCell *values,uint32_t count,
                                uint64_t *affected);
// Validate a pending block against metadata returned by altora_prepare_on.
// No network calls, ownership changes or writes to caller buffers.
AltoraReason altora_check_block(const AltoraMeta *meta,const AltoraBind *binds,uint32_t count);
// Bind all slots in metadata order. Returned text is owned by the statement
// until its next successful block execution or close. Empty input text means NULL.
AltoraReason altora_execute_block(AltoraClient *client,AltoraBind *binds,uint32_t count);
// Caller supplies space for limit * ncols cells, in row-major order.
// Text and exact values are valid until the next fetch or close of this statement.
AltoraReason altora_fetch_cells(AltoraClient *client,uint32_t limit,AltoraCell *rows,uint32_t *received);
// Numeric statements only. A v6-v11 batch with NULL is consumed and returns AR_TYPE_MISMATCH.
AltoraReason altora_fetch(AltoraClient *client,uint32_t limit,int64_t *rows,uint32_t *received);
// Consumes the statement even if remote release fails.
AltoraReason altora_close(AltoraClient *client);
#endif
