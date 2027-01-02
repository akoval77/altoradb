#ifndef ALTORA_BLOCK_BIND_H
#define ALTORA_BLOCK_BIND_H

#include "block-wire.h"
#include <stdbool.h>

// Scalar subset of sql-output.h. Keep the supplied byte count wide until
// validation so a value above UINT16_MAX cannot wrap to a valid stride.
enum { BLOCK_SQLT_CHR=1, BLOCK_SQLT_INT=3, BLOCK_SQLT_STR=5 };

typedef struct {
    void *data;
    int16_t *indicator;
    uint16_t *length,*rcode;
    uint16_t type;
    uint32_t bytes;
} BlockBuffer;

typedef uint64_t BlockDescriptor;

// Initialize with {0}. Keep at a stable address and use these P/R wrappers
// exclusively. Fields are internal. Serialize access with the channel.
typedef struct {
    BlockPlan plan;
    bool wide; // UTF-16LE if true, CP1251 otherwise
    BlockBuffer buffers[BLOCK_MAX_SLOTS];
    BlockDescriptor descriptors[BLOCK_MAX_SLOTS];
} BlockBindings;

PackageStatus block_bind_prepare(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session,const char *sql,uint32_t size,bool wide);
PackageStatus block_bind_release(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session);

// Local only. Use a zero descriptor or the descriptor previously returned
// for this slot of this preparation. Failure leaves both descriptor and
// registration unchanged. Keep the pointed-to storage live through use.
// Positions are one-based. Names are ASCII C strings in either profile.
PackageStatus block_bind_by_pos(BlockBindings *bindings,uint32_t position,
                                BlockDescriptor *descriptor,BlockBuffer buffer);
PackageStatus block_bind_by_name(BlockBindings *bindings,const char *name,
                                 BlockDescriptor *descriptor,BlockBuffer buffer);

// Borrow by one-based position until rebind, release, stale plan or close.
// NULL for an absent registration or unavailable preparation.
const BlockBuffer *block_bind_buffer(const BlockBindings *bindings,uint32_t position);

// Read the registered inputs and issue at most one E. This stage checks
// the reply but does not yet publish OUT data to application buffers.
PackageStatus block_bind_execute(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session);

#endif
