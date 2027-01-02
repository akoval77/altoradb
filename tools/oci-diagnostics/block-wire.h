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

// Initialize with {0}. Keep one instance per server plan. Do not copy or
// modify it while live. Serialize calls and keep the transport context alive.
typedef struct {
    PackageWire owner;
    uint64_t session,id;
    BlockDescription description;
} BlockPlan;

// P on an established v12 channel. Pass its session ID from H. Refusals
// leave the plan empty and the server code in the transport context.
PackageStatus block_prepare(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const char *sql,uint32_t size);

// Borrow the local description until release. NULL for an empty plan.
const BlockDescription *block_describe(const BlockPlan *plan);

// R on the same channel. Success or loss of the channel clears the plan.
PackageStatus block_release(BlockPlan *plan,const PackageWire *wire,uint64_t session);

#endif
