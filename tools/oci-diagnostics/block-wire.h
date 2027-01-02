#ifndef ALTORA_BLOCK_WIRE_H
#define ALTORA_BLOCK_WIRE_H

#include "package-wire.h"

enum { BLOCK_MAX_SLOTS=32, BLOCK_MAX_NAME=30, BLOCK_MAX_TEXT=32767 };
enum { BLOCK_IN=1, BLOCK_OUT=2, BLOCK_IN_OUT=3 };

typedef struct {
    char name[BLOCK_MAX_NAME+1];
    uint8_t direction;
    uint32_t width; // 0 for NUMBER, BLOCK_MAX_TEXT for VARCHAR2
} BlockSlot;

typedef struct {
    uint32_t count;
    BlockSlot slots[BLOCK_MAX_SLOTS];
} BlockDescription;

enum { BLOCK_NULL=0, BLOCK_NUMBER=1, BLOCK_TEXT=2 };

typedef struct {
    uint8_t tag;
    int64_t number;
    const char *text;
    uint32_t length;
} BlockValue;

// One per slot in P order. Zero unused fields. For text OUT and IN OUT,
// supply disjoint writable buffers of capacity bytes (no terminator).
typedef struct {
    BlockValue input;
    uint32_t capacity;
    char *output;
} BlockBind;

// One per channel. All fields and live plans must remain at stable
// addresses until R or channel close. Serialize operations per channel.
typedef struct BlockSession {
    void *context;
    const uint64_t *session;
    const char *error;
    struct BlockPlan *plans;
} BlockSession;

// Called by the transport on every close, including a failed G or T.
void block_disconnect(BlockSession *blocks);

// Initialize with {0}. Do not copy or modify a live plan.
typedef struct BlockPlan {
    struct BlockPlan *next;
    PackageWire owner;
    uint64_t session,id;
    BlockDescription description;
    BlockValue outputs[BLOCK_MAX_SLOTS];
    uint8_t available,stale;
} BlockPlan;

// P on an established v12 channel. Pass its session ID from H. Refusals
// leave the plan empty and the server code in the transport context.
PackageStatus block_prepare(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const char *sql,uint32_t size);

// Borrow until stale, released or disconnected. NULL if unavailable.
const BlockDescription *block_describe(const BlockPlan *plan);

// One E. Input text is UTF-8 without NUL. Empty input text becomes NULL.
// Every attempt invalidates earlier outputs, including on a local error.
// STALE_PACKAGE permits only R. NO_STATEMENT forgets the plan. On
// PACKAGE_REJECTED read wire->blocks->error before the next exchange.
PackageStatus block_execute(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const BlockBind *binds,uint32_t count);

// Zero-based P slot. NULL for an IN slot or unavailable result. SQL NULL
// has tag BLOCK_NULL. Borrow until the next E or release. Keep text buffers
// alive while reading outputs. Text can be empty even when non-NULL.
const BlockValue *block_output(const BlockPlan *plan,uint32_t slot);

// R on the same channel. Success or loss of the channel clears the plan.
PackageStatus block_release(BlockPlan *plan,const PackageWire *wire,uint64_t session);

#endif
