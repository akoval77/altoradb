#ifndef ALTORA_BLOCK_BIND_H
#define ALTORA_BLOCK_BIND_H

#include "block-wire.h"
#include <stdbool.h>

enum { BLOCK_SQLT_CHR=PACKAGE_SQLT_CHR, BLOCK_SQLT_INT=PACKAGE_SQLT_INT,
       BLOCK_SQLT_STR=PACKAGE_SQLT_STR };
typedef PackageBuffer BlockBuffer;
typedef PackageBindId BlockDescriptor;

// Initialize with {0}. Keep at a stable address and use these P/R wrappers
// exclusively. Fields are internal. Serialize access with the channel.
typedef struct {
    BlockPlan plan;
    bool pending; // checked description without a live plan
    bool wide; // UTF-16LE if true, CP1251 otherwise
    BlockBuffer buffers[BLOCK_MAX_SLOTS];
    BlockDescriptor descriptors[BLOCK_MAX_SLOTS];
} BlockBindings;

PackageStatus block_bind_prepare(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session,const char *sql,uint32_t size,bool wide);
PackageStatus block_bind_release(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session);

// The pending description is valid for registration and local preflight.
const BlockDescription *block_bind_describe(const BlockBindings *bindings);
bool block_bind_ready(BlockBindings *bindings);

// Local only. Use a zero descriptor or the descriptor previously returned
// for this slot of this preparation. Failure leaves both descriptor and
// registration unchanged. Keep the pointed-to storage live through use.
// Positions are one-based. Names are ASCII C strings in either profile.
// For NUMBER, bind a native signed int32_t or int64_t. OUT and IN OUT
// require an indicator. A non-NULL output uses the full registered width.
// NULL sets the length to zero and leaves the data bytes unchanged.
// A non-NULL input's optional length must equal the registered byte size.
// An indicator of -1 suppresses both the length and data reads.
PackageStatus block_bind_by_pos(BlockBindings *bindings,uint32_t position,
                                BlockDescriptor *descriptor,BlockBuffer buffer);
PackageStatus block_bind_by_name(BlockBindings *bindings,const char *name,
                                 BlockDescriptor *descriptor,BlockBuffer buffer);

// Borrow by one-based position until rebind, release, stale plan or close.
// NULL for an absent registration or unavailable preparation.
const BlockBuffer *block_bind_buffer(const BlockBindings *bindings,uint32_t position);

// Read registered inputs and issue at most one E. Publish all results on
// PACKAGE_OK only. PACKAGE_INPUT precedes E, PACKAGE_REJECTED is a server
// refusal, and PACKAGE_OUTPUT means E succeeded but local conversion failed.
// Server state may already have changed. Never retry automatically.
// Results live in the application buffers, not in block_output().
PackageStatus block_bind_execute(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session);

#endif
