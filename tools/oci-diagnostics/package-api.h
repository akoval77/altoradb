#ifndef ALTORA_PACKAGE_API_H
#define ALTORA_PACKAGE_API_H

#include <stdint.h>
#include <stddef.h>

typedef enum {
    PACKAGE_OK,
    PACKAGE_INPUT,
    PACKAGE_BAD_VERSION,
    PACKAGE_REJECTED,
    PACKAGE_TRANSPORT,
    PACKAGE_PROTOCOL,
    PACKAGE_OUTPUT // local conversion failed after successful E or F
} PackageStatus;

enum { PACKAGE_CODE_MAX=40 };

typedef struct {
    uint8_t part,invalid;
    uint32_t line,column;
    char code[PACKAGE_CODE_MAX+1];
} PackageResult;

typedef struct {
    PackageStatus status;
    char code[PACKAGE_CODE_MAX+1]; // server code for PACKAGE_REJECTED, otherwise empty
    uint8_t uncertain; // the operation may have taken effect despite the error
} PackageTxResult;

typedef enum { PACKAGE_CP1251=171, PACKAGE_UTF16LE=1000 } PackageProfile;

typedef enum { PACKAGE_NONE, PACKAGE_DDL, PACKAGE_BLOCK, PACKAGE_SELECT } PackageKind;
enum { PACKAGE_SPECIFICATION=1, PACKAGE_BODY=2 };

typedef struct PackageEnvironment PackageEnvironment;
typedef struct PackageSession PackageSession;
typedef struct PackageCommand PackageCommand;

enum { PACKAGE_DEFAULT=0, PACKAGE_DESCRIBE_ONLY=16 };
enum { PACKAGE_MAX_NAME=30, PACKAGE_MAX_SLOTS=32, PACKAGE_MAX_TEXT=32767 };
enum { PACKAGE_IN=1, PACKAGE_OUT=2, PACKAGE_IN_OUT=3 };

typedef struct {
    char name[PACKAGE_MAX_NAME+1]; // ASCII
    uint8_t direction;
    uint32_t width; // 0 for NUMBER, PACKAGE_MAX_TEXT for VARCHAR2
} PackageSlot;

typedef struct {
    uint32_t count;
    PackageSlot slots[PACKAGE_MAX_SLOTS];
} PackageBlockDescription;

// A copy of one prepared block slot, independent of the command lifetime.
typedef struct {
    uint8_t name[2*(PACKAGE_MAX_NAME+1)]; // Uppercase, no colon, terminated.
    uint32_t name_bytes; // Bytes in the command profile before the terminator.
    uint8_t direction;
    uint32_t width; // Same as PackageSlot.width.
} PackageBindInfo;

typedef struct DictionaryParam PackageParam;
typedef struct {
    uint8_t name[2*(PACKAGE_MAX_NAME+1)];
    uint32_t name_bytes; // In the session profile, excluding the terminator.
    uint16_t data_type,data_size,precision,char_size,charset_id;
    uint8_t scale,is_null,charset_form;
} PackageAttributes;

enum { PACKAGE_SQLT_CHR=1, PACKAGE_SQLT_NUM=2, PACKAGE_SQLT_INT=3, PACKAGE_SQLT_FLT=4,
       PACKAGE_SQLT_STR=5, PACKAGE_SQLT_VNU=6, PACKAGE_SQLT_UIN=68 };
typedef struct {
    void *data;
    int16_t *indicator;
    uint16_t *length,*rcode;
    uint16_t type;
    uint32_t bytes; // Per element, including space for the STR terminator.
} PackageBuffer;

typedef uint64_t PackageBindId;
typedef struct {
    uint64_t generation;
    uint32_t position;
} PackageDefineId;

enum { PACKAGE_FETCH_NEXT=2, PACKAGE_NO_DATA=100, PACKAGE_FETCH_ERROR=-1 };
typedef struct {
    int rc; // 0 for a full batch, 100 for a short or empty batch, -1 on error.
    PackageStatus status; // PACKAGE_OK for both 0 and 100.
} PackageFetch;

// Initialize all output handles to NULL. Serialize all operations in an
// environment, including its sessions and commands. Creating the environment
// is local. Each successful open adds one independent loopback connection.
PackageStatus package_environment_create(PackageEnvironment **environment,uint16_t port,
                                         int timeout_ms,PackageProfile profile);
PackageStatus package_environment_open(PackageEnvironment *environment,PackageSession **session);
// End only a session of this environment. Also accepts a disconnected
// session for cleanup. package_session_close can close either kind of session.
PackageStatus package_environment_end(PackageEnvironment *environment,PackageSession **session);

// No active session is required to allocate the command. Prepare requires
// an active session, binds the only one immediately, or defers selection
// when several are active. A change of active sessions resets unbound
// preparations. Ending the owner also resets its preparations. In either
// case this command can be prepared again in its original environment.
PackageStatus package_environment_command(PackageEnvironment *environment,PackageCommand **command);

// Closes and frees all remaining sessions. Their handles must no longer
// be used. Remaining commands are invalidated and must still be freed.
void package_environment_close(PackageEnvironment **environment);

// Standalone session. Serialize all operations on a session,
// including creation, use and release of its commands. One v12 connection
// to 127.0.0.1, one H and one text profile for the lifetime of the session.
// The timeout covers connect plus H, then each exchange separately.
PackageStatus package_session_open(PackageSession **session,uint16_t port,int timeout_ms,
                                   PackageProfile profile);

// One explicit transaction operation on a live standalone or environment
// session. No statement handle or Prepare is needed. A NULL or disconnected
// handle returns PACKAGE_INPUT locally. Never reuse a freed handle.
// The result is independent of all commands and later exchanges. Check
// uncertain even on a server rejection. Verify the outcome before any retry.
PackageTxResult package_session_commit(PackageSession *session);
PackageTxResult package_session_rollback(PackageSession *session);

// Pass an exact ASCII span in either text profile, without a terminator.
// Names match [A-Za-z][A-Za-z0-9_$]{0,29}. Invalid spans return
// PACKAGE_INPUT locally. The server checks keywords and owns the list
// of case-insensitive names, including the name SAVEPOINT itself.
PackageTxResult package_session_savepoint(PackageSession *session,const char *name,size_t bytes);
PackageTxResult package_session_rollback_to(PackageSession *session,const char *name,size_t bytes);

// Explicit creation permanently binds to the specified session, including
// a session opened through an environment. Neither operation
// opens a connection. Free clears the handle on success.
PackageStatus package_command_create(PackageSession *session,PackageCommand **command);
PackageStatus package_command_free(PackageCommand **command);

// Snapshot of this command's latest Prepare, Bind, Define, Execute, Fetch,
// cursor close or failed Free. Getters and other commands do not change it.
// PACKAGE_REJECTED supplies the server code. DDL returns PACKAGE_OK and
// the published part, with invalid, code and one-based coordinates for
// a warning. A temporary H refusal also retains BAD_VERSION. All other
// outcomes clear these fields. A saved copy remains
// valid after release. Transport/protocol errors invalidate every command
// of this session. Never retry automatically after an uncertain outcome.
PackageResult package_command_result(const PackageCommand *command);

// Application SQL in the session profile. Supply bytes without a terminator.
// A new prepare first releases any previous plan. A refused R on a live
// plan preserves it and stops preparation. DDL is local, SELECT and blocks
// send one P. With multiple active sessions and no explicit owner, use
// a separate v12 connection for P and R, then disconnect. Only the checked
// description and UTF-8 text survive a successful R. Metadata, Bind and
// Define are available before Execute. No command is executed by Prepare.
PackageStatus package_command_prepare(PackageCommand *command,const void *text,size_t bytes);
// Prepare uses syntax 1 and PACKAGE_DEFAULT. Prepare_ex accepts only this
// pair, checked after releasing the previous plan and before sending SQL.
PackageStatus package_command_prepare_ex(PackageCommand *command,const void *text,size_t bytes,
                                         uint32_t syntax,uint32_t mode);
// Read-only local attributes. SELECT=1, CREATE=5, ALTER=7, BEGIN=8,
// DECLARE=9. Count describes distinct block slots in P, not occurrences.
// Both return zero without a usable preparation. Neither changes diagnostics.
uint16_t package_command_statement_type(const PackageCommand *command);
uint32_t package_command_bind_count(const PackageCommand *command);
PackageKind package_command_kind(const PackageCommand *command);
// PACKAGE_SPECIFICATION or PACKAGE_BODY for DDL, zero otherwise.
uint8_t package_command_part(const PackageCommand *command);

// Local metadata. Borrow the block description until stale, new Prepare,
// release or disconnect. All positions are one-based. Free each parameter
// handle once, even after invalidation. Its attributes can be borrowed
// only on the originating SELECT preparation and until parameter free.
const PackageBlockDescription *package_command_describe(const PackageCommand *command);
// Copy the one-based slot in the application profile. On error out is
// unchanged. Like other getters, this preserves the command diagnostic.
PackageStatus package_command_bind_info(const PackageCommand *command,uint32_t position,
                                        PackageBindInfo *out);
uint32_t package_command_param_count(const PackageCommand *command);
PackageParam *package_command_param_get(const PackageCommand *command,uint32_t position);
const PackageAttributes *package_command_param_attributes(const PackageCommand *command,
                                                          const PackageParam *param);
void package_param_free(PackageParam **param);

// Bind scalar INT, STR or CHR (with length). For NUMBER use native signed
// int32_t (4 bytes) or int64_t (8 bytes). An optional INT input length
// must equal bytes on each Execute. Indicator -1 means NULL and skips
// both data and length reads. OUT and IN OUT require an indicator. A
// non-NULL INT output has the full registered length, even for zero.
// NULL leaves the data unchanged and sets the output length to zero.
// Pass zero or the live ID of this slot. Names are ASCII, with
// optional leading ':'. Keep buffers live through use. A failed Bind or
// Define changes neither the registration nor its ID.
PackageStatus package_command_bind_by_pos(PackageCommand *command,uint32_t position,
                                         PackageBindId *id,PackageBuffer buffer);
PackageStatus package_command_bind_by_name(PackageCommand *command,const char *name,
                                          PackageBindId *id,PackageBuffer buffer);

// Name in the command profile. Supply an exact byte span (optionally
// including a single final NUL), or -1 for a readable terminated string.
// At most 30 ASCII identifier characters, plus optional ':' and terminator.
// UTF-16LE lengths must be even. No alignment required. Shares IDs with
// both bind calls above. The name need only live until this call returns.
PackageStatus package_command_bind_by_text(PackageCommand *command,const void *name,int32_t bytes,
                                          PackageBindId *id,PackageBuffer buffer);

// SELECT only. Pass {0} or any live Define ID from this preparation.
// Supply disjoint arrays with capacity elements for data and each optional
// field. Keep them live until replacement, release or disconnect.
PackageStatus package_command_define_by_pos(PackageCommand *command,uint32_t position,
                                           PackageDefineId *id,PackageBuffer buffer,
                                           uint32_t capacity,uint32_t mode);

// For a deferred command, supply a live session in this environment.
// Invalid arguments or Bind values do not choose an owner. The first valid
// Execute chooses the owner even on a server refusal or warning. DDL sends
// one G per explicit Execute on that owner, without P. For a block or SELECT
// a final P on the owner verifies the description before the first E. A
// rejected final P or a changed description requires a fresh Prepare. A
// mismatch returns PACKAGE_INPUT unless R fails. While R is outstanding,
// only Free or a new Prepare may retry cleanup. No automatic fallback.
// Otherwise supply the owner. DDL and block require one iteration, DEFAULT.
// SELECT requires zero iterations. DESCRIBE_ONLY closes any existing
// cursor without executing. Invalid SELECT iterations or mode on the
// owning session reset both counters and disable Fetch until a new Execute.
// A foreign session leaves the cursor untouched. PACKAGE_OUTPUT means
// execution succeeded but conversion failed. No automatic retries or
// partial publication.
PackageStatus package_command_execute(PackageCommand *command,PackageSession *session,
                                     uint32_t iterations,uint32_t mode);

// SELECT only. NEXT, offset zero, DEFAULT. Check rows_fetched even for
// PACKAGE_NO_DATA. row_count counts published rows since Execute.
// A failed conversion consumes the batch and requires another Execute.
// Closing a cursor retains the preparation and Define registrations.
PackageFetch package_command_fetch(PackageCommand *command,uint32_t limit,
                                   uint16_t orientation,int32_t offset,uint32_t mode);
uint32_t package_command_rows_fetched(const PackageCommand *command);
uint32_t package_command_row_count(const PackageCommand *command);
PackageStatus package_command_close_cursor(PackageCommand *command);

// Closes the channel, clears the handle and invalidates this session's
// preparations. Explicitly bound commands remain safe to free only.
// An environment command can be prepared again on the remaining sessions.
void package_session_close(PackageSession **session);

#endif
