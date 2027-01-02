#include "dictionary-define.h"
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

PackageStatus dictionary_define_release(DictionaryDefines *defs) {
    if (!defs) return PACKAGE_INPUT;
    PackageStatus status=dictionary_release(&defs->plan);
    if (!defs->plan.id) *defs=(DictionaryDefines){0};
    return status;
}

uint32_t dictionary_param_count(const DictionaryDefines *defs) {
    const DictionaryDescription *d=defs ? dictionary_describe(&defs->plan) : NULL;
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
    if (!dictionary_param_count(defs)) return PACKAGE_INPUT;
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
