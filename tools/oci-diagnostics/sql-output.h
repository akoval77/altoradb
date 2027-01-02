#ifndef ALTORA_SQL_OUTPUT_H
#define ALTORA_SQL_OUTPUT_H

#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// Oracle OCI Programmer's Guide, Data Types, tables 5-2 and 5-3.
enum { SQLT_CHR=1, SQLT_NUM=2, SQLT_INT=3, SQLT_FLT=4, SQLT_STR=5,
       SQLT_VNU=6, SQLT_DAT=12, SQLT_UIN=68 };

typedef struct {
    void *data;
    int16_t *indicator;
    uint16_t *length,*rcode;
    uint16_t type,stride;
} Buffer;

static bool define_type(uint16_t type) {
    return (type>=SQLT_CHR && type<=SQLT_VNU) || type==SQLT_UIN;
}

static inline bool define_size(uint16_t type,int32_t bytes,bool wide) {
    if (!define_type(type) || bytes<=0 || bytes>UINT16_MAX) return false;
    switch (type) {
    case SQLT_NUM: return bytes==21 || bytes==22;
    case SQLT_VNU: return bytes==22;
    case SQLT_INT: case SQLT_UIN: return bytes==1 || bytes==2 || bytes==4 || bytes==8;
    case SQLT_FLT: return bytes==4 || bytes==8;
    default: {
        int unit=wide ? 2 : 1;
        return bytes%unit==0 && bytes>=(type==SQLT_STR ? 2 : 1)*unit;
    }
    }
}

// Unsigned negation also covers INT64_MIN.
static uint64_t magnitude(int64_t value) {
    return value<0 ? 0-(uint64_t)value : (uint64_t)value;
}

static inline bool fits_output(Buffer b,bool wide,int64_t value) {
    if (b.type==SQLT_INT && b.stride<8) {
        int64_t bound=INT64_C(1)<<(8*b.stride-1);
        return value>=-bound && value<bound;
    }
    if (b.type==SQLT_UIN)
        return value>=0 && (b.stride==8 || (uint64_t)value<(UINT64_C(1)<<(8*b.stride)));
    if (b.type==SQLT_CHR || b.type==SQLT_STR) {
        unsigned chars=1+(value<0)+(b.type==SQLT_STR);
        for (uint64_t n=magnitude(value);n>=10;n/=10) chars++;
        return chars*(wide ? 2 : 1)<=b.stride;
    }
    return true;
}

// An int64 needs at most ten base-100 digits. Remove trailing zero
// groups from the mantissa only, preserving the original exponent.
static uint16_t number_bytes(unsigned char *out,int64_t value) {
    if (!value) {
        out[0]=128;
        return 1;
    }
    unsigned char groups[10];
    unsigned count=0;
    for (uint64_t n=magnitude(value);n;n/=100) groups[count++]=n%100;
    unsigned first=0;
    while (!groups[first]) first++;
    unsigned exponent=count-1;
    out[0]=value<0 ? 62-exponent : 193+exponent;
    uint16_t bytes=1;
    while (count>first) {
        unsigned digit=groups[--count];
        out[bytes++]=value<0 ? 101-digit : digit+1;
    }
    if (value<0) out[bytes++]=102;
    return bytes;
}

static void finish_text(Buffer b,bool wide,unsigned char *out,unsigned bytes,bool is_null) {
    unsigned unit=wide ? 2 : 1;
    if (b.type==SQLT_STR) {
        if (!is_null) memset(out+bytes,0,unit);
    } else if (b.type==SQLT_CHR && !b.length) {
        for (unsigned i=bytes;i<b.stride;i+=unit) {
            out[i]=' ';
            if (wide) out[i+1]=0;
        }
    }
}

static inline uint16_t write_output(Buffer b,bool wide,uint32_t row,int64_t value) {
    unsigned char *out=(unsigned char *)b.data+row*b.stride;
    switch (b.type) {
    case SQLT_NUM: return number_bytes(out,value);
    case SQLT_VNU:
        out[0]=number_bytes(out+1,value);
        return 1+out[0];
    case SQLT_INT: case SQLT_UIN:
        // Win32 x86 is little-endian. Narrow only after checking the range.
        memcpy(out,&value,b.stride);
        return b.stride;
    case SQLT_FLT:
        if (b.stride==4) {
            float f=(float)value;
            memcpy(out,&f,sizeof(f));
        } else {
            double d=(double)value;
            memcpy(out,&d,sizeof(d));
        }
        return b.stride;
    default: {
        // SQLT_CHR and SQLT_STR. The length excludes the string terminator.
        unsigned char reversed[20];
        unsigned count=0;
        uint64_t n=magnitude(value);
        do {
            reversed[count++]='0'+n%10;
            n/=10;
        } while (n);
        if (value<0) reversed[count++]='-';
        unsigned unit=wide ? 2 : 1;
        unsigned bytes=count*unit;
        for (unsigned i=0;i<bytes;i+=unit) {
            out[i]=reversed[--count];
            if (wide) out[i+1]=0;
        }
        finish_text(b,wide,out,bytes,false);
        return bytes;
    }
    }
}

#endif
