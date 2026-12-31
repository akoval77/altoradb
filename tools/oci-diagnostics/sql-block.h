#ifndef ALTORA_SQL_BLOCK_H
#define ALTORA_SQL_BLOCK_H

// Staged scalar binds exist for just one Execute. Pin the Query (including all bind
// descriptors) while working outside the registry. Never keep application
// values or converted output in the Query across calls.
enum { LINE_UTF8=32767 };
typedef struct {
    union {
        AltoraBind slots[32];
        AltoraCell inputs[32];
    };
    Converted output[32];
    size_t size;
    unsigned char *cp1251;
    WCHAR scratch[];
} Block;

static void free_block(Block *block) {
    if (!block) return;
    SecureZeroMemory(block,block->size);
    HeapFree(GetProcessHeap(),0,block);
}

typedef struct { uintptr_t first,last; bool writable; } BindRange;

// Input-only buffers may be shared. No publication, including an IN
// return code, may overwrite a different field.
static bool add_range(BindRange *ranges,unsigned *count,const void *p,size_t bytes,bool writable) {
    if (!p) return true;
    uintptr_t first=(uintptr_t)p;
    if (bytes-1>UINTPTR_MAX-first) return false;
    uintptr_t last=first+(bytes-1);
    for (unsigned i=0;i<*count;i++) {
        BindRange r=ranges[i];
        if ((writable || r.writable) && first<=r.last && last>=r.first) return false;
    }
    ranges[(*count)++]=(BindRange){first,last,writable};
    return true;
}

// Reverse the exact single-byte mapping used for SQL and bind input.
// There is no replacement byte or best-fit path after a successful E.
static bool reverse_cp1251(Block *block) {
    unsigned char codes[254];
    int n=0;
    for (unsigned i=1;i<=255;i++) if (i!=0x98) codes[n++]=(unsigned char)i;
    if (MultiByteToWideChar(PROFILE_CP,MB_ERR_INVALID_CHARS,(const char *)codes,n,
                            block->scratch,n)!=n) return false;
    for (int i=0;i<n;i++) {
        WCHAR c=block->scratch[i];
        if (!c || block->cp1251[c]) return false;
        block->cp1251[c]=codes[i];
    }
    return true;
}

static AltoraReason read_input(Buffer b,bool wide,WCHAR *scratch,unsigned char *storage,int max_bytes,
                               AltoraCell *cell) {
    int16_t indicator=0;
    if (b.indicator) memcpy(&indicator,b.indicator,sizeof(indicator));
    if (indicator==-1) {
        cell->is_null=1;
        return AR_OK;
    }
    if (indicator) return AR_INPUT;
    if (b.type==SQLT_NUM || b.type==SQLT_VNU) {
        if (!number_to_wire(storage,b.data,b.stride,b.length,b.type==SQLT_VNU)) return AR_INPUT;
        cell->exact=storage;
        cell->bytes=20;
        return AR_OK;
    }
    uint16_t bytes=b.stride;
    if (b.length) memcpy(&bytes,b.length,sizeof(bytes));
    if (b.type==SQLT_DAT) {
        if (bytes!=7 || !date_to_wire(storage,b.data)) return AR_INPUT;
        cell->exact=storage;
        cell->bytes=7;
        return AR_OK;
    }
    if (b.type==SQLT_INT) {
        if (bytes!=4) return AR_INPUT;
        int32_t number;
        memcpy(&number,b.data,4);
        cell->number=number;
        return AR_OK;
    }

    unsigned unit=wide ? 2 : 1;
    if (bytes>b.stride || bytes%unit) return AR_INPUT;
    const unsigned char *data=b.data;
    if (b.type==SQLT_STR) {
        // Never scan past a supplied length, even in a larger buffer.
        if (b.length && bytes==b.stride) return AR_INPUT;
        unsigned limit=b.length ? bytes+unit : b.stride;
        unsigned end=0;
        while (end<limit && (data[end] || (wide && data[end+1]))) end+=unit;
        if (end==limit || (b.length && end!=bytes)) return AR_INPUT;
        bytes=(uint16_t)end;
    }
    if (!bytes) {
        cell->is_null=1;
        return AR_OK;
    }
    // Each input unit needs at least one UTF-8 byte.
    int units=bytes/unit;
    if (units>max_bytes) return AR_STRING_LENGTH;
    if (wide) memcpy(scratch,data,bytes);
    else if (memchr(data,0x98,bytes) ||
             MultiByteToWideChar(PROFILE_CP,MB_ERR_INVALID_CHARS,(const char *)data,bytes,
                                 scratch,units)!=units) return AR_BAD_ENCODING;
    int len=WideCharToMultiByte(CP_UTF8,WC_ERR_INVALID_CHARS,scratch,units,
                                (char *)storage,max_bytes,NULL,NULL);
    if (!len) return GetLastError()==ERROR_INSUFFICIENT_BUFFER ? AR_STRING_LENGTH : AR_BAD_ENCODING;
    if (memchr(storage,0,len)) return AR_BAD_ENCODING;
    cell->text=storage;
    cell->bytes=len;
    return AR_OK;
}

static AltoraReason stage_inputs(const Query *q,bool wide,Block **out) {
    const AltoraMeta *m=&q->meta;
    BindRange ranges[4*32];
    unsigned count=0;
    bool text=false,reverse=false;
    bool input_only=m->kind!=ALTORA_BLOCK;
    unsigned max_bytes=input_only ? TEXT_MAX_UTF8 : LINE_UTF8;
    // At most 32 inputs of LINE_UTF8 bytes and 32 outputs of UINT16_MAX
    // bytes, plus one UTF-16 scratch area and one optional lookup table.
    _Static_assert(sizeof(Block)+32ull*(LINE_UTF8+UINT16_MAX)+
                   sizeof(WCHAR)*LINE_UTF8+65536u<=SIZE_MAX,
                   "block storage must fit a Win32 allocation");
    size_t size=sizeof(Block);
    for (uint32_t i=0;i<m->nparams;i++) {
        if (!q->binds[i]) return AR_INPUT;
        Buffer b=q->binds[i]->buffer;
        bool write=m->direction[i]!=ALTORA_IN;
        if (!add_range(ranges,&count,b.data,b.stride,write) ||
            !add_range(ranges,&count,b.indicator,2,write) ||
            !add_range(ranges,&count,b.length,2,write) ||
            !add_range(ranges,&count,b.rcode,2,true)) return AR_INPUT;
        if (b.type==SQLT_NUM || b.type==SQLT_VNU) {
            size+=20;
        } else if (b.type==SQLT_DAT) {
            size+=7;
        } else if (b.type!=SQLT_INT) {
            text=true;
            if (m->direction[i]!=ALTORA_OUT) size+=max_bytes;
            if (write) {
                size+=b.stride;
                reverse=!wide;
            }
        }
    }
    unsigned units=text ? max_bytes : 0;
    size+=units*sizeof(WCHAR)+(reverse ? 65536 : 0);
    Block *block=HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,size);
    if (!block) return AR_MEMORY;
    *out=block;
    block->size=size;
    unsigned char *next=(unsigned char *)(block->scratch+units);
    if (reverse) {
        block->cp1251=next;
        next+=65536;
        if (!reverse_cp1251(block)) return AR_BAD_ENCODING;
    }
    for (uint32_t i=0;i<m->nparams;i++) {
        Buffer b=q->binds[i]->buffer;
        AltoraBind *slot=&block->slots[i];
        if (!input_only) slot->direction=m->direction[i];
        if (m->direction[i]!=ALTORA_OUT) {
            AltoraCell *cell=input_only ? &block->inputs[i] : &slot->value;
            AltoraReason reason=read_input(b,wide,block->scratch,next,max_bytes,cell);
            if (reason) return reason;
            // Integer SELECT binds still reject NULL before choosing a login.
            if (m->kind==ALTORA_SELECT && b.type==SQLT_INT && cell->is_null) return AR_INPUT;
            if (b.type==SQLT_NUM || b.type==SQLT_VNU) next+=20;
            else if (b.type==SQLT_DAT) next+=7;
            else if (b.type!=SQLT_INT) next+=max_bytes;
        }
        if (input_only || slot->direction==ALTORA_IN) continue;
        slot->capacity=4;
        if (m->param_bytes[i]) {
            // The server checks UTF-8 capacity before committing the read.
            // A byte can expand to at most one unit in the ENV encoding.
            unsigned capacity=b.stride/(wide ? 2 : 1)-(b.type==SQLT_STR);
            slot->capacity=capacity<LINE_UTF8 ? capacity : LINE_UTF8;
            block->output[i].text=next;
            next+=b.stride;
        }
    }
    return input_only ? AR_OK : altora_check_block(m,block->slots,m->nparams);
}

// The client has checked the frame, types, UTF-8 and individual capacities.
// Convert and copy every output under the channel lock, without allocating.
static AltoraReason stage_block_outputs(const Query *q,bool wide,Block *block) {
    for (uint32_t i=0;i<q->meta.nparams;i++) {
        AltoraBind *slot=&block->slots[i];
        const AltoraCell *v=&slot->value;
        if (slot->direction==ALTORA_IN || v->is_null) continue;
        Converted *out=&block->output[i];
        if (!q->meta.param_bytes[i]) {
            if (v->number<INT32_MIN || v->number>INT32_MAX) return AR_PROTOCOL;
            out->bytes=4;
            continue;
        }
        if (!v->bytes) continue;
        int n=MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,(const char *)v->text,v->bytes,
                                  block->scratch,LINE_UTF8);
        if (!n || (unsigned)n>slot->capacity) return AR_BAD_ENCODING;
        if (wide) memcpy(out->text,block->scratch,n*sizeof(WCHAR));
        else for (int j=0;j<n;j++) {
            unsigned char c=block->cp1251[block->scratch[j]];
            if (!c) return AR_BAD_ENCODING;
            out->text[j]=c;
        }
        out->bytes=(uint16_t)(n*(wide ? 2 : 1));
    }
    return AR_OK;
}

static void publish_block(const Query *q,bool wide,const Block *block) {
    for (uint32_t i=0;i<q->meta.nparams;i++) {
        Buffer b=q->binds[i]->buffer;
        const AltoraBind *slot=&block->slots[i];
        if (slot->direction!=ALTORA_IN) {
            int16_t indicator=slot->value.is_null ? -1 : 0;
            const Converted *out=&block->output[i];
            if (!indicator) {
                if (b.type==SQLT_INT) {
                    int32_t number=(int32_t)slot->value.number;
                    memcpy(b.data,&number,4);
                } else {
                    memcpy(b.data,out->text,out->bytes);
                    finish_text(b,wide,b.data,out->bytes,false);
                }
            }
            memcpy(b.indicator,&indicator,2);
            if (b.length) memcpy(b.length,&out->bytes,2);
        }
        if (b.rcode) memset(b.rcode,0,2);
    }
}
#endif
