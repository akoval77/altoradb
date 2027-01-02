#include "dictionary-define.h"
#include <iconv.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

struct DictionaryParam {
    uint64_t generation;
    DictionaryAttributes attributes;
};

// A channel may reuse both server IDs and wrapper addresses. Reserve the
// generation before P so exhaustion cannot leave a prepared plan behind.
static uint64_t new_generation(void) {
    static _Atomic uint64_t last=0;
    uint64_t id=atomic_load(&last);
    while (id!=UINT64_MAX) {
        if (atomic_compare_exchange_weak(&last,&id,id+1)) return id+1;
    }
    return 0;
}

PackageStatus dictionary_define_prepare(DictionaryDefines *defs,const PackageWire *wire,
                                        const char *sql,uint32_t size,
                                        const DictionaryDescription *projection,bool wide) {
    if (!defs || defs->plan.id) return PACKAGE_INPUT;
    *defs=(DictionaryDefines){0};
    uint64_t generation=new_generation();
    if (!generation) return PACKAGE_INPUT;
    PackageStatus status=dictionary_prepare(&defs->plan,wire,sql,size,projection);
    if (status==PACKAGE_OK) {
        defs->generation=generation;
        defs->wide=wide;
    }
    return status;
}

PackageStatus dictionary_define_defer(DictionaryDefines *defs,
                                      const DictionaryDescription *projection,bool wide) {
    uint64_t generation=new_generation();
    if (!generation) return PACKAGE_INPUT;
    *defs=(DictionaryDefines){.plan.description=*projection,.generation=generation,
                              .wide=wide,.pending=true};
    return PACKAGE_OK;
}

PackageStatus dictionary_define_release(DictionaryDefines *defs) {
    if (!defs) return PACKAGE_INPUT;
    PackageStatus status=dictionary_release(&defs->plan);
    if (!defs->plan.id) *defs=(DictionaryDefines){0};
    return status;
}

uint32_t dictionary_param_count(const DictionaryDefines *defs) {
    if (!defs) return 0;
    const DictionaryDescription *d=defs->pending ? &defs->plan.description :
                                                  dictionary_describe(&defs->plan);
    return d && defs->generation ? d->count : 0;
}

DictionaryParam *dictionary_param_get(const DictionaryDefines *defs,uint32_t position) {
    if (!position || position>dictionary_param_count(defs)) return NULL;
    const DictionaryColumn *column=&defs->plan.description.columns[position-1];
    unsigned unit=defs->wide ? 2 : 1;
    size_t length=strlen(column->name);
    for (size_t i=0;i<length;i++) {
        if ((uint8_t)column->name[i]>127) return NULL;
    }

    DictionaryParam *param=calloc(1,sizeof(*param));
    if (!param) return NULL;
    param->generation=defs->generation;
    DictionaryAttributes *a=&param->attributes;
    for (size_t i=0;i<length;i++) a->name[i*unit]=(uint8_t)column->name[i];
    a->name_bytes=length*unit;
    a->precision=column->precision;
    a->scale=column->scale;
    a->is_null=column->nulls==DICTIONARY_NULLABLE;
    if (column->tag==DICTIONARY_NUMBER) {
        a->data_type=DICTIONARY_SQLT_NUM;
        a->data_size=22;
    } else {
        a->data_type=DICTIONARY_SQLT_CHR;
        a->char_size=column->width;
        a->data_size=column->width*unit;
        a->charset_id=defs->wide ? 1000 : 171;
        a->charset_form=1;
    }
    return param;
}

const DictionaryAttributes *dictionary_param_attributes(const DictionaryDefines *defs,
                                                        const DictionaryParam *param) {
    if (!param || !dictionary_param_count(defs) || param->generation!=defs->generation)
        return NULL;
    return &param->attributes;
}

void dictionary_param_free(DictionaryParam **param) {
    if (param) {
        free(*param);
        *param=NULL;
    }
}

PackageStatus dictionary_define_execute(DictionaryDefines *defs,uint32_t iters,uint32_t mode) {
    if (!dictionary_param_count(defs) || defs->pending) return PACKAGE_INPUT;
    defs->total=defs->fetched=0;
    defs->executed=false;
    if (iters || (mode!=DICTIONARY_DEFAULT && mode!=DICTIONARY_DESCRIBE_ONLY))
        return PACKAGE_INPUT;
    if (mode==DICTIONARY_DESCRIBE_ONLY)
        return defs->plan.cursor ? dictionary_close_cursor(&defs->plan) : PACKAGE_OK;
    PackageStatus status=dictionary_execute(&defs->plan);
    defs->executed=status==PACKAGE_OK;
    return status;
}

const DictionaryArray *dictionary_define_buffer(const DictionaryDefines *defs,uint32_t position) {
    if (!position || position>dictionary_param_count(defs)) return NULL;
    const DictionaryArray *array=&defs->arrays[position-1];
    return array->capacity ? array : NULL;
}

PackageStatus dictionary_define_by_pos(DictionaryDefines *defs,uint32_t position,
                                       DictionaryDefineId *id,Buffer buffer,uint32_t bytes,
                                       uint32_t capacity,uint32_t mode) {
    if (!id || !position || position>dictionary_param_count(defs) ||
        !buffer.data || !capacity || mode!=DICTIONARY_DEFAULT ||
        bytes>UINT16_MAX || !define_size(buffer.type,bytes,defs->wide)) return PACKAGE_INPUT;
    if (defs->plan.description.columns[position-1].tag==DICTIONARY_TEXT &&
        buffer.type!=SQLT_CHR && buffer.type!=SQLT_STR) return PACKAGE_INPUT;

    if ((id->generation || id->position) &&
        (id->generation!=defs->generation || !dictionary_define_buffer(defs,id->position)))
        return PACKAGE_INPUT;
    buffer.stride=(uint16_t)bytes;
    defs->arrays[position-1]=(DictionaryArray){buffer,capacity};
    *id=(DictionaryDefineId){defs->generation,position};
    return PACKAGE_OK;
}

typedef struct {
    uintptr_t first,last;
} OutputRange;

static bool add_output(OutputRange *ranges,unsigned *count,const void *data,size_t bytes) {
    if (!data || !bytes) return true;
    uintptr_t first=(uintptr_t)data;
    if (bytes-1>UINTPTR_MAX-first) return false;
    uintptr_t last=first+(bytes-1);
    for (unsigned i=0;i<*count;i++)
        if (first<=ranges[i].last && ranges[i].first<=last) return false;
    ranges[(*count)++]=(OutputRange){first,last};
    return true;
}

// Rows are bounded by dictionary_limit (at most 1024), strides by UINT16_MAX.
static bool arrays_ready(const DictionaryDefines *defs,uint32_t rows) {
    OutputRange ranges[4*DICTIONARY_MAX_COLUMNS];
    unsigned count=0;
    for (uint32_t c=0;c<defs->plan.description.count;c++) {
        const DictionaryArray *a=&defs->arrays[c];
        Buffer b=a->buffer;
        if (!b.data || a->capacity<rows ||
            !add_output(ranges,&count,b.data,rows*b.stride) ||
            !add_output(ranges,&count,b.indicator,rows*sizeof(*b.indicator)) ||
            !add_output(ranges,&count,b.length,rows*sizeof(*b.length)) ||
            !add_output(ranges,&count,b.rcode,rows*sizeof(*b.rcode))) return false;
    }
    return true;
}

typedef struct {
    char *text;
    uint16_t bytes;
} ConvertedText;

// As for Bind, use explicit stateless encodings and check the round trip.
// A converter can silently discard Unicode tag characters even without IGNORE.
static bool convert_text(iconv_t decode,iconv_t encode,char *scratch,
                         const DictionaryCell *cell,ConvertedText *out,size_t capacity) {
    char *src=(char *)cell->text,*dest=out->text;
    size_t input=cell->length,left=capacity;
    if (iconv(decode,&src,&input,&dest,&left) || input) return false;
    out->bytes=(uint16_t)(capacity-left);

    src=out->text;
    input=out->bytes;
    dest=scratch;
    left=cell->length;
    return !iconv(encode,&src,&input,&dest,&left) && !input && !left &&
           !memcmp(scratch,cell->text,cell->length);
}

static bool stage_cells(const DictionaryDefines *defs,const DictionaryBatch *batch,
                        ConvertedText *out,char *text,char *scratch) {
    unsigned unit=defs->wide ? 2 : 1;
    const char *encoding=defs->wide ? "UTF-16LE" : "CP1251";
    iconv_t decode=(iconv_t)-1,encode=(iconv_t)-1;
    bool ok=false;
    uint32_t cols=defs->plan.description.count;
    for (uint32_t i=0;i<batch->count*cols;i++) {
        const DictionaryCell *cell=&batch->cells[i];
        Buffer b=defs->arrays[i%cols].buffer;
        if (cell->tag==DICTIONARY_NULL) {
            if (!b.indicator) goto done;
        } else if (cell->tag==DICTIONARY_NUMBER) {
            if (!fits_output(b,defs->wide,cell->number)) goto done;
        } else {
            out[i]=(ConvertedText){text,0};
            if (!cell->length) continue;
            if (decode==(iconv_t)-1) {
                decode=iconv_open(encoding,"UTF-8");
                encode=iconv_open("UTF-8",encoding);
                if (decode==(iconv_t)-1 || encode==(iconv_t)-1) goto done;
            }
            size_t capacity=unit*cell->length;
            if (!convert_text(decode,encode,scratch,cell,&out[i],capacity) ||
                out[i].bytes+(b.type==SQLT_STR ? unit : 0)>b.stride) goto done;
            text+=out[i].bytes;
        }
    }
    ok=true;
done:
    if (decode!=(iconv_t)-1) iconv_close(decode);
    if (encode!=(iconv_t)-1) iconv_close(encode);
    return ok;
}

static void publish_cells(const DictionaryDefines *defs,const DictionaryBatch *batch,
                          const ConvertedText *out) {
    uint32_t cols=defs->plan.description.count;
    for (uint32_t c=0;c<cols;c++) {
        Buffer b=defs->arrays[c].buffer;
        for (uint32_t r=0;r<batch->count;r++) {
            uint32_t i=r*cols+c;
            const DictionaryCell *cell=&batch->cells[i];
            uint16_t bytes=0;
            if (cell->tag==DICTIONARY_NUMBER) {
                bytes=write_output(b,defs->wide,r,cell->number);
            } else if (cell->tag==DICTIONARY_TEXT) {
                unsigned char *dest=(unsigned char *)b.data+r*b.stride;
                bytes=out[i].bytes;
                if (bytes) memcpy(dest,out[i].text,bytes);
                finish_text(b,defs->wide,dest,bytes,false);
            }
            // DATA_LENGTH is the only nullable column. Leave its data untouched.
            int16_t indicator=cell->tag==DICTIONARY_NULL ? -1 : 0;
            if (b.indicator) memcpy(b.indicator+r,&indicator,sizeof(indicator));
            if (b.length) memcpy(b.length+r,&bytes,sizeof(bytes));
            if (b.rcode) memset(b.rcode+r,0,sizeof(*b.rcode));
        }
    }
}

static PackageStatus deliver_batch(const DictionaryDefines *defs,const DictionaryBatch *batch) {
    uint32_t cols=defs->plan.description.count;
    if (!batch->count) return PACKAGE_OK;

    // F already checked tags, lengths and UTF-8. At most 1024*32 cells and
    // one frame of text. Reserve at most two output bytes per UTF-8 byte
    // plus one reusable UTF-8 buffer for checking the longest text cell.
    size_t slots=batch->count*cols,bytes=0,longest=0;
    for (size_t i=0;i<slots;i++) {
        size_t n=batch->cells[i].length;
        bytes+=n;
        if (n>longest) longest=n;
    }
    size_t capacity=bytes*(defs->wide ? 2 : 1);
    ConvertedText *out=malloc(slots*sizeof(*out)+capacity+longest);
    if (!out) return PACKAGE_OUTPUT;
    char *text=(char *)(out+slots);
    bool ok=stage_cells(defs,batch,out,text,text+capacity);
    if (ok) publish_cells(defs,batch,out);
    free(out);
    return ok ? PACKAGE_OK : PACKAGE_OUTPUT;
}

PackageStatus dictionary_define_deliver(const DictionaryDefines *defs) {
    if (!dictionary_param_count(defs) || !defs->executed) return PACKAGE_INPUT;
    const DictionaryBatch *batch=dictionary_batch(&defs->plan);
    if (!batch || !arrays_ready(defs,batch->count)) return PACKAGE_INPUT;
    return deliver_batch(defs,batch);
}

DictionaryFetch dictionary_define_fetch(DictionaryDefines *defs,uint32_t limit,
                                        uint16_t orientation,int32_t offset,uint32_t mode) {
    const DictionaryFetch invalid={DICTIONARY_FETCH_ERROR,PACKAGE_INPUT};
    if (!defs) return invalid;
    defs->fetched=0;
    if (!defs->executed || !dictionary_param_count(defs) || !defs->plan.cursor ||
        orientation!=DICTIONARY_FETCH_NEXT || offset || mode ||
        !limit || limit>dictionary_limit(&defs->plan)) return invalid;
    if (defs->plan.exhausted) return (DictionaryFetch){DICTIONARY_NO_DATA,PACKAGE_OK};
    if (!arrays_ready(defs,limit)) return invalid;

    PackageStatus status=dictionary_fetch(&defs->plan,limit);
    if (status==PACKAGE_OK) {
        const DictionaryBatch *batch=dictionary_batch(&defs->plan);
        status=batch->count>UINT32_MAX-defs->total ? PACKAGE_OUTPUT : deliver_batch(defs,batch);
        if (status==PACKAGE_OK) {
            defs->fetched=batch->count;
            defs->total+=batch->count;
            return (DictionaryFetch){batch->count<limit ? DICTIONARY_NO_DATA : 0,PACKAGE_OK};
        }
    }
    // F may have consumed rows, including on a local conversion failure.
    // Only a new E can restore a known position. Keep total and registrations
    // on a surviving plan, leaving channel/plan invalidation to dictionary-wire.
    defs->executed=false;
    return (DictionaryFetch){DICTIONARY_FETCH_ERROR,status};
}
