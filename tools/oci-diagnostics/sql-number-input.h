#ifndef ALTORA_SQL_NUMBER_INPUT_H
#define ALTORA_SQL_NUMBER_INPUT_H

#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// H10 scalar NUMBER, after checking the NULL indicator. length points to
// a possibly unaligned OCI ub2. NUM requires it, VNU counts the prefix too.
// wire receives exactly 20 bytes on success and is untouched on failure.
static inline bool number_to_wire(unsigned char *wire,const unsigned char *data,
                                  size_t capacity,const void *length,bool vnu) {
    if (!wire || !data || !capacity) return false;
    uint16_t n=0;
    if (length) {
        memcpy(&n,length,sizeof(n));
        if (!n || n>capacity) return false;
    }
    if (vnu) {
        unsigned body=*data++;
        if (body+1>capacity || (length && n!=body+1)) return false;
        n=body;
    }
    if (!n || n>21) return false;
    if (n==1) {
        if (*data!=128) return false;
        memset(wire,0,20);
        return true;
    }

    // 128 with a mantissa is the lowest positive exponent, not zero.
    bool negative=data[0]<128;
    int exponent=negative ? 62-data[0] : data[0]-193;
    int groups=n-1;
    if (negative && groups<20 && data[groups]!=102) return false;
    if (negative && data[groups]==102) groups--;
    if (!groups) return false;

    unsigned char value[20]={0};
    int scale=2*(groups-1-exponent);
    for (int i=1;i<=groups;i++) {
        unsigned digit=negative ? 101u-data[i] : (unsigned)data[i]-1;
        if (digit>99 || (!digit && (i==1 || i==groups))) return false;
        // With 20 groups both ends must contribute only one digit each.
        // Remove the alignment zero before multiplication to fit 38 digits.
        bool trim=i==groups && digit%10==0;
        if (groups==20 && ((i==1 && digit>=10) || (i==groups && !trim))) return false;
        if (trim) scale--;
        unsigned carry=trim ? digit/10 : digit;
        for (unsigned j=0;j<16;j++) {
            carry+=(trim ? 10u : 100u)*value[j];
            value[j]=(unsigned char)carry;
            carry>>=8;
        }
        if (carry) return false;
    }
    if (negative) {
        unsigned carry=1;
        for (unsigned i=0;i<16;i++) {
            carry+=255-value[i];
            value[i]=(unsigned char)carry;
            carry>>=8;
        }
    }
    for (unsigned i=0;i<4;i++) value[16+i]=(unsigned char)((uint32_t)scale>>(8*i));
    memcpy(wire,value,20);
    return true;
}

#endif
