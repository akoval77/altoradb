#ifndef ALTORA_DICTIONARY_DEFINE_H
#define ALTORA_DICTIONARY_DEFINE_H

#include "dictionary-wire.h"
#include "sql-output.h"

enum { DICTIONARY_DEFAULT=0, DICTIONARY_DESCRIBE_ONLY=16 };
enum { DICTIONARY_SQLT_CHR=SQLT_CHR, DICTIONARY_SQLT_NUM=SQLT_NUM };

// Keep both parts together. A scalar Bind ID or a parameter pointer
// cannot identify a Define, even if its value matches the generation.
typedef struct {
    uint64_t generation;
    uint32_t position;
} DictionaryDefineId;

typedef struct {
    Buffer buffer;
    uint32_t capacity; // Rows in data and each supplied auxiliary array.
} DictionaryArray;

// Initialize with {0}. Keep the wrapper at a stable address, use only
// these P/E/F/X/R wrappers and serialize operations with the channel.
typedef struct {
    DictionaryPlan plan;
    uint64_t generation;
    uint32_t fetched,total;
    bool wide,executed;
    DictionaryArray arrays[DICTIONARY_MAX_COLUMNS];
} DictionaryDefines;

typedef struct DictionaryParam DictionaryParam;
typedef struct {
    uint8_t name[2*(DICTIONARY_MAX_NAME+1)];
    uint32_t name_bytes; // Excludes the one- or two-byte terminator.
    uint16_t data_type,data_size,precision,char_size,charset_id;
    uint8_t scale,is_null,charset_form;
} DictionaryAttributes;

// Fixed dictionary projections have ASCII identifiers. SQL is UTF-8.
// Application profile: CP1251 or, when wide is true, UTF-16LE.
PackageStatus dictionary_define_prepare(DictionaryDefines *defs,const PackageWire *wire,
                                        const char *sql,uint32_t size,
                                        const DictionaryDescription *projection,bool wide);
PackageStatus dictionary_define_release(DictionaryDefines *defs);

// Zero iterations only. DESCRIBE_ONLY closes an existing cursor without
// executing the SELECT. Fetch requires a successful DEFAULT execution.
PackageStatus dictionary_define_execute(DictionaryDefines *defs,uint32_t iters,uint32_t mode);

// Local only. Pass {0} or a live Define ID of any position of this P.
// Supply bytes separately, before narrowing to Buffer.stride. The input
// stride is ignored. On success replace just this position and return its
// ID. Keep all supplied arrays live until replacement, R or disconnect.
// Failure changes neither the ID nor any registration.
PackageStatus dictionary_define_by_pos(DictionaryDefines *defs,uint32_t position,
                                       DictionaryDefineId *id,Buffer buffer,uint32_t bytes,
                                       uint32_t capacity,uint32_t mode);
// Borrow by one-based position until replacement, R or disconnect.
const DictionaryArray *dictionary_define_buffer(const DictionaryDefines *defs,uint32_t position);

enum { DICTIONARY_FETCH_NEXT=2, DICTIONARY_NO_DATA=100, DICTIONARY_FETCH_ERROR=-1 };
typedef struct {
    int rc; // 0 for a full batch, 100 for a short or empty batch, -1 on error.
    PackageStatus status; // PACKAGE_OK for both 0 and 100.
} DictionaryFetch;

// One forward batch, zero offset and mode. Read fetched (ROWS_FETCHED)
// even on NO_DATA. total (ROW_COUNT) counts only published rows since E.
// Argument/array checks precede F. An error after F requires a new E on
// a surviving plan. No automatic retry. DESCRIBE_ONLY closes the cursor.
DictionaryFetch dictionary_define_fetch(DictionaryDefines *defs,uint32_t limit,
                                        uint16_t orientation,int32_t offset,uint32_t mode);

// Local conversion of the current dictionary_batch only. Application
// arrays must be disjoint and independent of the plan and wire storage.
// PACKAGE_INPUT for missing batch or invalid arrays, PACKAGE_OUTPUT for
// conversion failure. On either error all application arrays are unchanged.
// Does not advance the cursor, retain cells or update Fetch counters.
PackageStatus dictionary_define_deliver(const DictionaryDefines *defs);

// Local metadata from P. Count is zero without a live preparation.
// Get returns an independent descriptor or NULL for failure. Positions
// start at one. Borrow attributes only for this preparation, until free.
// Free every descriptor once, even after R, a new P or channel loss.
uint32_t dictionary_param_count(const DictionaryDefines *defs);
DictionaryParam *dictionary_param_get(const DictionaryDefines *defs,uint32_t position);
const DictionaryAttributes *dictionary_param_attributes(const DictionaryDefines *defs,
                                                        const DictionaryParam *param);
void dictionary_param_free(DictionaryParam **param);

#endif
