#ifndef ALTORA_SQL_EXACT_H
#define ALTORA_SQL_EXACT_H

#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// Non-NULL v7 fields only. The caller checks the tag and remaining wire
// length (16 or 7). Return the exact OCI length, or 0 without any writes.
// Use out == NULL with the same capacity to validate before publishing a batch.
// Oracle OCI 19c, Data Types, NUMBER, VARNUM and DATE.
static inline uint16_t exact_number(unsigned char *out,size_t capacity,const unsigned char *wire,
                                    unsigned precision,unsigned scale,bool vnu) {
    if (!wire || !precision || precision>38 || scale>precision) return 0;

    // Take the absolute value in unsigned bytes, even for the i128 minimum.
    bool negative=(wire[15]&128)!=0;
    unsigned char mag[16];
    unsigned carry=negative;
    for (unsigned i=0;i<16;i++) {
        unsigned n=(negative ? 255-wire[i] : wire[i])+carry;
        mag[i]=(unsigned char)n;
        carry=n>>8;
    }

    // An odd scale needs a trailing decimal zero to align the radix point
    // between pairs of digits. Even 2^127 * 10 fits in 20 base-100 groups.
    unsigned odd=scale%2,count=0;
    unsigned char groups[20];
    for (unsigned i=16;i>0;i--) {
        carry=mag[i-1]*(odd ? 10u : 1u);
        for (unsigned j=0;j<count;j++) {
            carry+=256u*groups[j];
            groups[j]=carry%100;
            carry/=100;
        }
        while (carry) {
            groups[count++]=carry%100;
            carry/=100;
        }
    }

    unsigned char encoded[22];
    uint16_t n=vnu ? 1 : 0;
    if (!count) {
        encoded[n++]=128;
    } else {
        if (2*count-(groups[count-1]<10)>precision+odd) return 0;
        int exponent=(int)count-1-(int)((scale+1)/2);
        encoded[n++]=negative ? 62-exponent : 193+exponent;
        unsigned first=0;
        while (!groups[first]) first++;
        // A negative NUMBER with all 20 mantissa bytes omits the terminator.
        bool terminate=negative && count-first<20;
        while (count>first) {
            unsigned digit=groups[--count];
            encoded[n++]=negative ? 101-digit : digit+1;
        }
        if (terminate) encoded[n++]=102;
    }
    if (capacity<n) return 0;
    if (vnu) encoded[0]=n-1;
    if (out) memcpy(out,encoded,n);
    return n;
}

static inline uint16_t exact_date(unsigned char *out,size_t capacity,const unsigned char *wire) {
    if (!wire || capacity<7) return 0;
    unsigned year=wire[0]+256u*wire[1],month=wire[2],day=wire[3];
    if (!year || year>9999 || !month || month>12) return 0;
    static const unsigned char days[]={31,28,31,30,31,30,31,31,30,31,30,31};
    bool leap=year%4==0 && (year%100!=0 || year%400==0);
    unsigned limit=days[month-1]+(month==2 && leap);
    if (!day || day>limit || wire[4]>23 || wire[5]>59 || wire[6]>59) return 0;
    if (out) {
        unsigned char date[7]={100+year/100,100+year%100,month,day,
                               wire[4]+1,wire[5]+1,wire[6]+1};
        memcpy(out,date,7);
    }
    return 7;
}

// Convert a seven-byte SQLT_DAT input to the v9 wire format. Each year
// component must be canonical before combining the century and year.
static inline bool date_to_wire(unsigned char *wire,const unsigned char *date) {
    if (date[0]<100 || date[0]>199 || date[1]<100 || date[1]>199) return false;
    unsigned year=100u*(date[0]-100)+(date[1]-100);
    unsigned char value[7]={year&255,year>>8,date[2],date[3],
                            date[4]-1,date[5]-1,date[6]-1};
    if (!exact_date(NULL,7,value)) return false;
    memcpy(wire,value,7);
    return true;
}

#endif
