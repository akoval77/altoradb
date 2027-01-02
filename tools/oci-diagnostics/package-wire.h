#ifndef ALTORA_PACKAGE_WIRE_H
#define ALTORA_PACKAGE_WIRE_H

#include <stdint.h>

typedef enum {
    PACKAGE_OK,
    PACKAGE_INPUT,
    PACKAGE_BAD_VERSION,
    PACKAGE_REJECTED,
    PACKAGE_TRANSPORT,
    PACKAGE_PROTOCOL,
    PACKAGE_OUTPUT // local bind conversion failed after successful E
} PackageStatus;

// One per channel. All fields and live plans must remain at stable
// addresses until R or channel close. Serialize operations per channel.
typedef struct BlockSession {
    void *context;
    const uint64_t *session;
    const char *error;
    struct BlockPlan *plans;
    struct DictionaryPlan *dictionary;
} BlockSession;

typedef struct {
    void *context;
    // One synchronous exchange. The transport owns framing, request IDs (none
    // for H) and the outer status. Return only the payload on success. Never
    // truncate to capacity. Map BAD_VERSION explicitly and retain other server
    // codes in context on PACKAGE_REJECTED. Do not retain the buffer pointers.
    PackageStatus (*exchange)(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length);
    // Invalidate the channel without another request. Safe if already closed.
    void (*close)(void *context);
    // Required for block and dictionary operations. Owned by the transport and shared by
    // all wrappers of the same channel. Invalidate its plans on close.
    BlockSession *blocks;
} PackageWire;

typedef struct {
    uint64_t session;
    uint16_t port;
    uint8_t secret[16];
} PackageHello;

// Negotiate v12 once on a fresh channel. Failed exchanges close the channel.
// Never log the returned control data. Call package_forget when done with it.
PackageStatus package_hello(const PackageWire *wire,PackageHello *hello);
void package_forget(PackageHello *hello);

enum { PACKAGE_SPECIFICATION=1, PACKAGE_BODY=2, PACKAGE_CODE_MAX=40 };

typedef struct {
    uint8_t part,invalid;
    uint32_t line,column;
    char code[PACKAGE_CODE_MAX+1];
} PackageResult;

// Same grammar for server refusals and publication warnings.
int package_code_valid(const uint8_t *code,uint32_t length);

// Check the exact UTF-8 span before retaining a copy or sending it.
int package_sql_valid(const char *sql,uint32_t size);

// One G on an established v12 channel. sql is UTF-8 without a terminator.
// PACKAGE_OK means published, even when invalid is set (one-based location
// and code). Other results clear all fields. Only protocol/transport errors
// invalidate the channel. Never resend G after an uncertain outcome.
PackageStatus package_ddl(const PackageWire *wire,const char *sql,uint32_t size,
                          uint8_t expected_part,PackageResult *result);

#endif
