#include "block-bind.h"
#include <stdatomic.h>
#include <stddef.h>

PackageStatus block_bind_prepare(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session,const char *sql,uint32_t size,bool wide) {
    if (!bindings || bindings->plan.id) return PACKAGE_INPUT;
    // A channel close can clear the embedded plan independently of R.
    *bindings=(BlockBindings){.wide=wide};
    return block_prepare(&bindings->plan,wire,session,sql,size);
}

PackageStatus block_bind_release(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session) {
    if (!bindings) return PACKAGE_INPUT;
    PackageStatus status=block_release(&bindings->plan,wire,session);
    if (!bindings->plan.id) *bindings=(BlockBindings){0};
    return status;
}

// Neither plan addresses nor server IDs are unique across preparations.
// Issue local handles once, including across independent channels.
static BlockDescriptor new_descriptor(void) {
    static _Atomic uint64_t last=0;
    uint64_t id=atomic_load(&last);
    while (id!=UINT64_MAX) {
        if (atomic_compare_exchange_weak(&last,&id,id+1)) return id+1;
    }
    return 0;
}

static int valid_buffer(const BlockSlot *slot,bool wide,BlockBuffer b) {
    if (!b.data || (slot->direction!=BLOCK_IN && !b.indicator)) return 0;
    if (!slot->width) return b.type==BLOCK_SQLT_INT && b.bytes==4;
    if (!b.bytes || b.bytes>UINT16_MAX || (wide && b.bytes%2)) return 0;
    return b.type==BLOCK_SQLT_STR || (b.type==BLOCK_SQLT_CHR && b.length);
}

static PackageStatus bind_slot(BlockBindings *bindings,uint32_t index,
                               BlockDescriptor *descriptor,BlockBuffer buffer) {
    if (!descriptor || !valid_buffer(&bindings->plan.description.slots[index],
                                      bindings->wide,buffer)) return PACKAGE_INPUT;
    BlockDescriptor id=bindings->descriptors[index];
    if (*descriptor && *descriptor!=id) return PACKAGE_INPUT;
    if (!id) {
        id=new_descriptor();
        if (!id) return PACKAGE_INPUT;
    }
    bindings->buffers[index]=buffer;
    bindings->descriptors[index]=id;
    *descriptor=id;
    return PACKAGE_OK;
}

PackageStatus block_bind_by_pos(BlockBindings *bindings,uint32_t position,
                                BlockDescriptor *descriptor,BlockBuffer buffer) {
    const BlockDescription *d=bindings ? block_describe(&bindings->plan) : NULL;
    if (!d || !position || position>d->count) return PACKAGE_INPUT;
    return bind_slot(bindings,position-1,descriptor,buffer);
}

static int matches(const char *name,const char *slot) {
    while (*slot) {
        unsigned char c=*name++;
        if (c>='a' && c<='z') c-='a'-'A';
        if (c!=*slot++) return 0;
    }
    return !*name;
}

PackageStatus block_bind_by_name(BlockBindings *bindings,const char *name,
                                 BlockDescriptor *descriptor,BlockBuffer buffer) {
    const BlockDescription *d=bindings ? block_describe(&bindings->plan) : NULL;
    if (!d || !name) return PACKAGE_INPUT;
    if (*name==':') ++name;
    for (uint32_t i=0;i<d->count;i++) {
        if (matches(name,d->slots[i].name)) return bind_slot(bindings,i,descriptor,buffer);
    }
    return PACKAGE_INPUT;
}

const BlockBuffer *block_bind_buffer(const BlockBindings *bindings,uint32_t position) {
    const BlockDescription *d=bindings ? block_describe(&bindings->plan) : NULL;
    if (!d || !position || position>d->count || !bindings->descriptors[position-1]) return NULL;
    return &bindings->buffers[position-1];
}
