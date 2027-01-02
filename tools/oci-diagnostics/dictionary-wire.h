#ifndef ALTORA_DICTIONARY_WIRE_H
#define ALTORA_DICTIONARY_WIRE_H

#include "package-wire.h"

enum { DICTIONARY_MAX_COLUMNS=32, DICTIONARY_MAX_NAME=30 };
enum { DICTIONARY_NUMBER=1, DICTIONARY_TEXT=2 };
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

// Initialize with {0}. Do not copy or modify a live plan. Keep the
// transport context alive on the same connection until release.
typedef struct {
    PackageWire owner;
    uint64_t id,cursor;
    DictionaryDescription description;
} DictionaryPlan;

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

#endif
