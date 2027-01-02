#ifndef ALTORA_DICTIONARY_WIRE_H
#define ALTORA_DICTIONARY_WIRE_H

#include "package-wire.h"

enum { DICTIONARY_MAX_COLUMNS=32, DICTIONARY_MAX_NAME=PACKAGE_MAX_NAME };
enum { DICTIONARY_NULL=0, DICTIONARY_NUMBER=1, DICTIONARY_TEXT=2 };
enum { DICTIONARY_REQUIRED=1, DICTIONARY_NULLABLE=2 };

typedef struct {
    char name[DICTIONARY_MAX_NAME+1];
    uint8_t tag,nulls,precision,scale;
    uint32_t width;
} DictionaryColumn;

typedef struct {
    uint32_t count;
    DictionaryColumn columns[DICTIONARY_MAX_COLUMNS];
} DictionaryDescription;

typedef struct {
    uint8_t tag;
    int64_t number;
    const char *text;
    uint32_t length;
} DictionaryCell;

typedef struct {
    uint32_t count;
    const DictionaryCell *cells; // Row-major. Text has no terminator.
} DictionaryBatch;

// Initialize with {0}. Keep the plan and channel at stable addresses
// until R or disconnect. Do not copy a live plan.
typedef struct DictionaryPlan {
    struct DictionaryPlan *next;
    PackageWire owner;
    uint64_t session,id,cursor;
    uint32_t row_width,received;
    uint8_t exhausted;
    DictionaryBatch batch;
    DictionaryDescription description;
} DictionaryPlan;

// Required on every transport close, including failures of other operations.
void dictionary_disconnect(BlockSession *session);

// P on an established v12 channel. Supply a fixed dictionary SELECT in
// UTF-8 without NUL and its exact projection in order. No bind parameters.
PackageStatus dictionary_prepare(DictionaryPlan *plan,const PackageWire *wire,
                                 const char *sql,uint32_t size,
                                 const DictionaryDescription *projection);

// Local copy validated against P. Borrow until release or channel failure.
const DictionaryDescription *dictionary_describe(const DictionaryPlan *plan);

// E replaces any previous cursor. X closes just the cursor. R releases
// the plan together with its cursor, if any.
PackageStatus dictionary_execute(DictionaryPlan *plan);
PackageStatus dictionary_close_cursor(DictionaryPlan *plan);
PackageStatus dictionary_release(DictionaryPlan *plan);

// The largest legal F on this projection, or zero without a live plan.
uint32_t dictionary_limit(const DictionaryPlan *plan);

// Fetch one batch. Repeat while count==limit, including a final empty F
// for an exact multiple. A short batch leaves the cursor open for X or R.
// Borrow the complete batch until the next F attempt, E, X, R or disconnect.
// On failure no batch is available. Read refusals from the channel.
PackageStatus dictionary_fetch(DictionaryPlan *plan,uint32_t limit);
const DictionaryBatch *dictionary_batch(const DictionaryPlan *plan);

#endif
