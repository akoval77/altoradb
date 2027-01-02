#ifndef ALTORA_PACKAGE_PLANS_H
#define ALTORA_PACKAGE_PLANS_H

#include "block-wire.h"
#include "dictionary-wire.h"

// Accept a successful P reply into empty, stable plan storage. Registration
// happens only after validation. The caller closes the channel on failure.
enum { PACKAGE_PREPARED_MAX=8+1+4+4+DICTIONARY_MAX_COLUMNS*(1+DICTIONARY_MAX_NAME+8) };
int block_accept(BlockPlan *plan,const PackageWire *wire,const uint8_t *reply,uint32_t length);
int dictionary_accept(DictionaryPlan *plan,const PackageWire *wire,const uint8_t *reply,
                      uint32_t length,const DictionaryDescription *expected,int *matches);

// Block and SELECT plans share a single ID space and 16 slots. Let P
// report STATEMENT_LIMIT normally. A successful 17th P violates the protocol.
static inline int package_plan_available(const BlockSession *session,uint64_t id) {
    unsigned count=0;
    for (const BlockPlan *p=session->plans;p;p=p->next) {
        if (p->id==id) return 0;
        ++count;
    }
    for (const DictionaryPlan *p=session->dictionary;p;p=p->next) {
        if (p->id==id) return 0;
        ++count;
    }
    return count<16;
}

#endif
