#include "block-bind.h"
#include <stdatomic.h>
#include <stddef.h>
#include <iconv.h>
#include <stdlib.h>
#include <string.h>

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

typedef struct {
    uintptr_t first,last;
    bool writable;
} Range;

// Validate every address range before reading even the first indicator.
// Input-only fields may alias each other. An IN return code is writable.
static bool add_range(Range *ranges,unsigned *count,const void *data,size_t bytes,bool write) {
    if (!data) return true;
    uintptr_t first=(uintptr_t)data;
    if (bytes-1>UINTPTR_MAX-first) return false;
    uintptr_t last=first+(bytes-1);
    for (unsigned i=0;i<*count;i++) {
        Range r=ranges[i];
        if ((write || r.writable) && first<=r.last && last>=r.first) return false;
    }
    ranges[(*count)++]=(Range){first,last,write};
    return true;
}

static bool measure(const BlockBindings *bindings,const BlockDescription *d,size_t *size) {
    Range ranges[4*BLOCK_MAX_SLOTS];
    unsigned count=0;
    *size=0;
    for (uint32_t i=0;i<d->count;i++) {
        if (!bindings->descriptors[i]) return false;
        BlockBuffer b=bindings->buffers[i];
        const BlockSlot *s=&d->slots[i];
        bool write=s->direction!=BLOCK_IN;
        if (!add_range(ranges,&count,b.data,b.bytes,write) ||
            !add_range(ranges,&count,b.indicator,2,write) ||
            !add_range(ranges,&count,b.length,2,write) ||
            !add_range(ranges,&count,b.rcode,2,true)) return false;
        // At most 32 slots with two separate 32767-byte UTF-8 areas each.
        if (s->width && s->direction!=BLOCK_OUT) *size+=BLOCK_MAX_TEXT;
        if (s->width && write) *size+=BLOCK_MAX_TEXT;
    }
    return true;
}

static bool read_text(BlockBuffer b,bool wide,uint16_t bytes,char *storage,BlockValue *v) {
    unsigned unit=wide ? 2 : 1;
    if (bytes>b.bytes || bytes%unit) return false;
    if (b.type==BLOCK_SQLT_STR) {
        if (b.length && bytes==b.bytes) return false;
        unsigned limit=b.length ? bytes+unit : b.bytes;
        const uint8_t *p=b.data;
        unsigned end=0;
        while (end<limit && (p[end] || (wide && p[end+1]))) end+=unit;
        if (end==limit || (b.length && end!=bytes)) return false;
        bytes=(uint16_t)end;
    }
    if (!bytes) return true;

    // Explicit, stateless encodings. Reject invalid or incomplete input,
    // non-reversible conversions and expansion past the wire limit.
    if (!wide && memchr(b.data,0x98,bytes)) return false;
    iconv_t converter=iconv_open("UTF-8",wide ? "UTF-16LE" : "CP1251");
    if (converter==(iconv_t)-1) return false;
    char *source=b.data,*dest=storage;
    size_t input=bytes,remaining=BLOCK_MAX_TEXT;
    size_t result=iconv(converter,&source,&input,&dest,&remaining);
    iconv_close(converter);
    if (result || input) return false;
    uint32_t length=BLOCK_MAX_TEXT-remaining;
    if (!length || memchr(storage,0,length)) return false;
    *v=(BlockValue){.tag=BLOCK_TEXT,.text=storage,.length=length};
    return true;
}

static bool read_input(BlockBuffer b,bool wide,char *storage,BlockValue *v) {
    int16_t indicator=0;
    if (b.indicator) memcpy(&indicator,b.indicator,sizeof(indicator));
    if (indicator==-1) return true; // zero-initialized BLOCK_NULL
    if (indicator) return false;
    uint16_t bytes=(uint16_t)b.bytes;
    if (b.length) memcpy(&bytes,b.length,sizeof(bytes));
    if (b.type!=BLOCK_SQLT_INT) return read_text(b,wide,bytes,storage,v);
    if (bytes!=4) return false;
    int32_t number;
    memcpy(&number,b.data,sizeof(number));
    *v=(BlockValue){.tag=BLOCK_NUMBER,.number=number};
    return true;
}

static bool stage(const BlockBindings *bindings,const BlockDescription *d,
                  BlockBind *slots,char *next) {
    unsigned unit=bindings->wide ? 2 : 1;
    for (uint32_t i=0;i<d->count;i++) {
        const BlockSlot *s=&d->slots[i];
        BlockBuffer b=bindings->buffers[i];
        BlockBind *slot=&slots[i];
        if (s->direction!=BLOCK_OUT) {
            if (!read_input(b,bindings->wide,next,&slot->input)) return false;
            if (s->width) next+=BLOCK_MAX_TEXT;
        }
        if (s->direction==BLOCK_IN) continue;
        slot->capacity=4;
        if (s->width) {
            unsigned capacity=b.bytes/unit-(b.type==BLOCK_SQLT_STR);
            slot->capacity=capacity<BLOCK_MAX_TEXT ? capacity : BLOCK_MAX_TEXT;
            slot->output=next;
            next+=BLOCK_MAX_TEXT;
        }
    }
    return true;
}

PackageStatus block_bind_execute(BlockBindings *bindings,const PackageWire *wire,
                                 uint64_t session) {
    if (!bindings) return PACKAGE_INPUT;
    BlockPlan *plan=&bindings->plan;
    block_clear_outputs(plan);
    const BlockDescription *d=block_describe(plan);
    size_t bytes;
    if (!d || !measure(bindings,d,&bytes)) return PACKAGE_INPUT;
    BlockBind slots[BLOCK_MAX_SLOTS]={0};
    char *storage=bytes ? malloc(bytes) : NULL;
    if (bytes && !storage) return PACKAGE_INPUT;
    PackageStatus status=PACKAGE_INPUT;
    if (stage(bindings,d,slots,storage))
        status=block_execute(plan,wire,session,slots,d->count);
    block_clear_outputs(plan);
    free(storage);
    return status;
}
