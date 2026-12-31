// Synthetic round trips through the result encoder and H10 input decoder.
#include "sql-number-input.h"
#include "sql-exact.h"
#include <assert.h>
#include <stdio.h>

static unsigned roundtrips,checks;

// Independent fixture in four little-endian 32-bit limbs.
static void fixture(unsigned char *out,const char *digits,unsigned count,bool neg,int scale) {
    uint32_t limbs[4]={0};
    for (unsigned i=0;i<count;i++) {
        uint64_t c=digits[i]-'0';
        for (unsigned j=0;j<4;j++) {
            c+=10ull*limbs[j];
            limbs[j]=(uint32_t)c;
            c>>=32;
        }
        assert(!c);
    }
    if (neg) {
        for (unsigned j=0;j<4;j++) limbs[j]=~limbs[j];
        for (unsigned j=0;j<4 && !++limbs[j];j++) {}
    }
    memcpy(out,limbs,16);
    int32_t s=scale;
    memcpy(out+16,&s,4);
}

// Success checks all bytes and sentinels, failure checks atomicity.
static void check(const unsigned char *data,size_t cap,int len,bool vnu,const unsigned char *want) {
    unsigned char out[22],expected[22],unaligned[3];
    memset(out,0xa5,sizeof(out));
    memcpy(expected,out,22);
    if (want) memcpy(expected+1,want,20);
    uint16_t n=(uint16_t)len;
    memcpy(unaligned+1,&n,2);
    assert(number_to_wire(out+1,data,cap,len<0 ? NULL : unaligned+1,vnu)==(want!=NULL));
    assert(!memcmp(out,expected,22));
    checks++;
}

static void roundtrip(const char *digits,unsigned p,unsigned s,bool neg) {
    unsigned char input[20],expected[20],buf[24];
    fixture(input,digits,p,neg,s);
    unsigned significant=p;
    while (significant && digits[significant-1]=='0') significant--;
    fixture(expected,digits,significant,neg,significant ? (int)s-(int)(p-significant) : 0);
    for (unsigned vnu=0;vnu<=1;vnu++) {
        memset(buf,0xee,sizeof(buf));
        unsigned char *data=buf+1;
        int n=exact_number(data,22,input,p,s,vnu);
        assert(n>0);
        check(data,n,n,vnu,expected);
        check(data,22,n,vnu,expected);
        check(data,n,-1,vnu,vnu ? expected : NULL);
        check(data,n-1,n,vnu,NULL);
        check(data,22,0,vnu,NULL);
        if (vnu) {
            check(data,n-1,-1,true,NULL);
            check(data,22,n-1,true,NULL);
            check(data,23,n+1,true,NULL);
        }
        roundtrips++;
    }
}

static void all_precisions(void) {
    uint32_t state=42;
    char d[38];
    for (unsigned p=1;p<=38;p++) for (unsigned s=0;s<=p;s++) {
        for (unsigned sign=0;sign<2;sign++) {
            memset(d,'0',p);
            roundtrip(d,p,s,sign);
            d[0]='1';
            roundtrip(d,p,s,sign);
            d[p-1]='1';
            roundtrip(d,p,s,sign);
            memset(d,'9',p);
            roundtrip(d,p,s,sign);
            for (unsigned i=0;i<p;i++) {
                state=state*1664525u+1013904223u;
                d[i]='0'+(state>>16)%10;
            }
            roundtrip(d,p,s,sign);
        }
    }
}

// Test exponent encodings outside the encoder's column scale range too.
static void exponents(void) {
    unsigned char in[4],expected[20];
    for (int e=-65;e<=62;e++) for (int neg=0;neg<=1;neg++) {
        in[0]=neg ? 62-e : 193+e;
        in[2]=102;
        for (int byte=0;byte<=255;byte++) {
            in[1]=byte;
            int g=neg ? 101-byte : byte-1;
            bool valid=g>=1 && g<=99;
            if (valid) {
                int32_t coeff=(neg ? -1 : 1)*(g%10 ? g : g/10);
                int32_t scale=-2*e-(g%10==0);
                memset(expected,neg ? 255 : 0,16);
                memcpy(expected,&coeff,4);
                memcpy(expected+16,&scale,4);
            }
            check(in,2+neg,2+neg,false,valid ? expected : NULL);
        }
    }
}

static void reject(const unsigned char *body,unsigned n) {
    unsigned char buf[23];
    buf[0]=n;
    memcpy(buf+1,body,n);
    check(buf+1,n,n,false,NULL);
    check(buf,n+1,n+1,true,NULL);
    check(buf,n+1,-1,true,NULL);
}
#define BAD(...) do { const unsigned char b[]={__VA_ARGS__}; reject(b,sizeof(b)); } while (0)

// Literal VNU fields, independent of the result encoder. The OCI length
// includes the prefix, while the leading byte counts only the body.
static void prefix_lengths(void) {
    const unsigned char vnu[]={2,193,2,0};
    const unsigned char one[20]={1};
    check(vnu,3,3,true,one);
    check(vnu,3,-1,true,one);
    check(vnu,4,2,true,NULL);
    check(vnu,4,4,true,NULL);
    check(vnu,2,-1,true,NULL);
    check(vnu+1,2,2,false,one);
    check(vnu+1,2,-1,false,NULL);
}

static void malformed(void) {
    unsigned char buf[23]={0};
    check(NULL,22,1,false,NULL);
    check(buf,0,-1,true,NULL);
    check(buf,22,65535,false,NULL);
    check(buf,22,-1,true,NULL);
    buf[0]=255;
    check(buf,22,-1,true,NULL);
    assert(!number_to_wire(NULL,buf,22,NULL,true));
    BAD(0); BAD(127); BAD(129); BAD(255); BAD(255,101);
    BAD(128,1); BAD(193,1,2); BAD(193,2,1); BAD(193,2,102);
    BAD(62,102); BAD(62,100); BAD(62,100,100); BAD(62,100,102,102);
    BAD(62,101,100,102); BAD(62,100,101,102); BAD(62,100,102,100,102);
    for (int neg=0;neg<=1;neg++) {
        memset(buf,neg ? 2 : 100,sizeof(buf));
        buf[0]=neg ? 62 : 193;
        reject(buf,21); // 40 digits
        buf[1]=neg ? 92 : 10;
        reject(buf,21); // 39 digits, no alignment zero
        buf[20]=neg ? 11 : 91;
        buf[21]=102;
        reject(buf,22); // 20 groups plus extra byte
        buf[1]=neg ? 91 : 11;
        reject(buf,21); // 39 digits even after trimming
        if (neg) reject(buf,20); // 19 groups without terminator
    }
}

int main(void) {
    const uint16_t little=1;
    assert(*(const unsigned char *)&little==1);
    all_precisions();
    exponents();
    prefix_lengths();
    malformed();
    printf("OK roundtrips=%u checks=%u\n",roundtrips,checks);
    return 0;
}
