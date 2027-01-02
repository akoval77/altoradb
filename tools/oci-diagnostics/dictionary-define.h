#ifndef ALTORA_DICTIONARY_DEFINE_H
#define ALTORA_DICTIONARY_DEFINE_H

#include "dictionary-wire.h"
#include <stdbool.h>

enum { DICTIONARY_DEFAULT=0, DICTIONARY_DESCRIBE_ONLY=16 };
enum { DICTIONARY_SQLT_CHR=1, DICTIONARY_SQLT_NUM=2 };

// Initialize with {0}. Keep the wrapper at a stable address, use only
// these P/E/R wrappers and serialize operations with the channel.
typedef struct {
    DictionaryPlan plan;
    uint64_t generation;
    uint32_t fetched,total;
    bool wide,executed;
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
