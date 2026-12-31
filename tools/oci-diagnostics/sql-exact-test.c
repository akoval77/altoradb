// ALT-114. Standalone synthetic tests. No DLL, network or Oracle installation.
#include "sql-exact.h"
#include <assert.h>
#include <stdio.h>

// Build a signed little-endian v7 fixture directly from decimal digits.
static void coefficient(unsigned char wire[16],const char *digits) {
    bool negative=digits[0]=='-';
    memset(wire,0,16);
    for (const char *p=digits+negative;*p;p++) {
        assert(*p>='0' && *p<='9');
        unsigned carry=*p-'0';
        for (unsigned i=0;i<16;i++) {
            carry+=10*wire[i];
            wire[i]=(unsigned char)carry;
            carry>>=8;
        }
        assert(!carry);
    }
    if (negative) {
        unsigned carry=1;
        for (unsigned i=0;i<16;i++) {
            carry+=255-wire[i];
            wire[i]=(unsigned char)carry;
            carry>>=8;
        }
    }
}

static void number(const char *digits,unsigned p,unsigned s,const unsigned char *expected,size_t n) {
    unsigned char raw[17],out[24],blank[24];
    coefficient(raw+1,digits); // unaligned wire and output
    memset(blank,0xa5,sizeof(blank));
    for (unsigned vnu=0;vnu<=1;vnu++) {
        size_t len=n+vnu;
        memcpy(out,blank,sizeof(out));
        assert(exact_number(NULL,22,raw+1,p,s,vnu)==len);
        assert(!exact_number(out+1,len-1,raw+1,p,s,vnu));
        assert(!memcmp(out,blank,sizeof(out)));
        assert(exact_number(out+1,len,raw+1,p,s,vnu)==len);
        if (vnu) assert(out[1]==n);
        assert(out[0]==0xa5 && !memcmp(out+1+vnu,expected,n));
        assert(!memcmp(out+1+len,blank,sizeof(out)-1-len));
    }
}

#define NUM(d,p,s,...) do { \
    const unsigned char expected[]={__VA_ARGS__}; \
    number(d,p,s,expected,sizeof(expected)); \
} while (0)

static void numbers(void) {
    NUM("0",1,0,128);
    NUM("0",38,37,128);
    NUM("5",1,0,193,6);
    NUM("-5",1,0,62,96,102);
    NUM("-1231",5,2,62,89,70,102);
    NUM("12300",5,3,193,13,31);
    NUM("100000",6,3,194,2);
    NUM("-100000",6,3,61,100,102);
    NUM("10101",5,4,193,2,2,2);
    NUM("10001",5,4,193,2,1,2);
    NUM("1",1,1,192,11);
    NUM("-1",3,3,64,91,102);
    NUM("1",38,38,174,2);
    NUM("-1",38,38,81,100,102);
    NUM("-9223372036854775808",19,0,53,92,79,68,29,98,33,47,24,43,93,102);
    NUM("18446744073709551616",20,0,202,19,45,68,45,8,38,10,56,17,17);
    // 38 digits, odd scale. All 20 groups are needed in both signs.
    NUM("99999999999999999999999999999999999999",38,1,
        211,10,100,100,100,100,100,100,100,100,100,100,100,100,100,100,100,100,100,100,91);
    NUM("-99999999999999999999999999999999999999",38,1,
        44,92,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,11);
    NUM("-99999999999999999999999999999999999990",38,1,
        44,92,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,102);

    unsigned char raw[16]={0},out[22]={0},empty[22]={0};
    assert(!exact_number(out,22,raw,0,0,false));
    assert(!exact_number(out,22,raw,39,0,true));
    assert(!exact_number(out,22,raw,5,6,true));
    raw[15]=128; // Most negative i128
    assert(!exact_number(out,22,raw,38,37,true));
    assert(!exact_number(out,22,raw,38,38,false));
    for (unsigned p=1;p<=38;p++) {
        char digits[41];
        for (unsigned sign=0;sign<2;sign++) {
            digits[0]='-';
            char *v=digits+1;
            const char *literal=sign ? digits : v;
            memset(v,'9',p);
            v[p]=0;
            coefficient(raw,literal);
            for (unsigned s=0;s<=p;s++) assert(exact_number(NULL,22,raw,p,s,true));
            v[0]='1';
            memset(v+1,'0',p);
            v[p+1]=0;
            coefficient(raw,literal);
            for (unsigned s=0;s<=p;s++) assert(!exact_number(out,22,raw,p,s,false));
        }
    }
    assert(!memcmp(out,empty,sizeof(out)));
}

static void dates(void) {
    static const unsigned char pairs[][14]={
        {1,0,1,1,0,0,0,          100,101,1,1,1,1,1},
        {0xd0,7,2,29,0,0,0,      120,100,2,29,1,1,1},
        {0xe8,7,2,29,23,59,59,   120,124,2,29,24,60,60},
        {15,39,12,31,23,59,59,   199,199,12,31,24,60,60}
    };
    static const unsigned char invalid[][7]={
        {0,0,1,1}, {16,39,1,1}, {1,0,0,1}, {1,0,13,1}, {1,0,3,0},
        {108,7,2,29}, {52,8,2,29}, {0xe8,7,2,30}, {0xe8,7,4,31},
        {1,0,1,1,24}, {1,0,1,1,0,60}, {1,0,1,1,0,0,60}
    };
    unsigned char out[9]={0},empty[9]={0};
    for (size_t i=0;i<sizeof(invalid)/sizeof(*invalid);i++)
        assert(!exact_date(out+1,7,invalid[i]));
    assert(!exact_date(out+1,6,pairs[0]));
    assert(!memcmp(out,empty,sizeof(out)));
    for (size_t i=0;i<sizeof(pairs)/sizeof(*pairs);i++) {
        assert(exact_date(NULL,7,pairs[i])==7);
        assert(exact_date(out+1,7,pairs[i])==7);
        assert(!out[0] && !out[8] && !memcmp(out+1,pairs[i]+7,7));
    }
}

int main(void) {
    numbers();
    dates();
    puts("PASS exact NUMBER, VARNUM and DATE");
    return 0;
}
