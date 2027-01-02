#include "package-wire.h"
#include <string.h>

static uint16_t get16(const uint8_t *p) {
    return (uint16_t)(p[0] | (uint16_t)p[1]<<8);
}

static uint32_t get32(const uint8_t *p) {
    return get16(p) | (uint32_t)get16(p+2)<<16;
}

static uint64_t get64(const uint8_t *p) {
    return get32(p) | (uint64_t)get32(p+4)<<32;
}

static void wipe(void *data,size_t size) {
    volatile unsigned char *p=data;
    while (size--) *p++=0;
}

void package_forget(PackageHello *hello) {
    if (hello) wipe(hello,sizeof(*hello));
}

PackageStatus package_hello(const PackageWire *wire,PackageHello *hello) {
    package_forget(hello);
    if (!hello || !wire || !wire->exchange || !wire->close) return PACKAGE_INPUT;

    const uint8_t version=12;
    uint8_t reply[31]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'H',&version,1,reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (length!=sizeof(reply) || reply[0]!=version || get32(reply+1)!=4095 ||
            !get64(reply+5) || !get16(reply+13)) {
            status=PACKAGE_PROTOCOL;
        } else {
            hello->session=get64(reply+5);
            hello->port=get16(reply+13);
            memcpy(hello->secret,reply+15,sizeof(hello->secret));
        }
    }
    wipe(reply,sizeof(reply));
    if (status!=PACKAGE_OK) wire->close(wire->context);
    return status;
}

enum { MAX_SQL=65536, CODE_OFFSET=10 };

// Check the original bytes without converting them or consulting the locale.
int package_sql_valid(const char *sql,uint32_t size) {
    if (!sql || !size || size>MAX_SQL) return 0;
    const uint8_t *p=(const uint8_t *)sql;
    const uint8_t *end=p+size;
    while (p<end) {
        uint8_t c=*p++;
        if (!c) return 0;
        if (c<0x80) continue;
        if (c<0xc2 || c>0xf4) return 0;
        int count=c<0xe0 ? 1 : c<0xf0 ? 2 : 3;
        if (end-p<count) return 0;
        // Exclude overlong encodings, surrogates and values above U+10FFFF.
        if ((c==0xe0 && *p<0xa0) || (c==0xed && *p>=0xa0) ||
            (c==0xf0 && *p<0x90) || (c==0xf4 && *p>=0x90)) return 0;
        while (count--) {
            if ((*p++ & 0xc0)!=0x80) return 0;
        }
    }
    return 1;
}

int package_code_valid(const uint8_t *code,uint32_t length) {
    if (!code || !length || length>PACKAGE_CODE_MAX) return 0;
    for (uint32_t i=0;i<length;i++) {
        uint8_t c=code[i];
        if (c>='A' && c<='Z') continue;
        if (i && ((c>='0' && c<='9') || c=='_' || c=='-')) continue;
        return 0;
    }
    return 1;
}

static int point_name(const char *name,size_t bytes) {
    if (!name || !bytes || bytes>PACKAGE_MAX_NAME) return 0;
    for (size_t i=0;i<bytes;i++) {
        unsigned char c=name[i];
        if ((c>='a' && c<='z') || (c>='A' && c<='Z')) continue;
        if (i && ((c>='0' && c<='9') || c=='_' || c=='$')) continue;
        return 0;
    }
    return 1;
}

PackageStatus package_transaction(const PackageWire *wire,PackageTxOperation operation,
                                  const char *name,size_t bytes) {
    if (!wire || !wire->exchange || !wire->close || !wire->blocks ||
        wire->context!=wire->blocks->context || !wire->blocks->error ||
        !wire->blocks->session || !*wire->blocks->session) return PACKAGE_INPUT;
    const char *prefix;
    switch (operation) {
    case PACKAGE_TX_COMMIT:
    case PACKAGE_TX_ROLLBACK:
        if (name || bytes) return PACKAGE_INPUT;
        prefix=operation==PACKAGE_TX_COMMIT ? "commit" : "rollback";
        break;
    case PACKAGE_TX_SAVEPOINT:
    case PACKAGE_TX_ROLLBACK_TO:
        if (!point_name(name,bytes)) return PACKAGE_INPUT;
        prefix=operation==PACKAGE_TX_SAVEPOINT ? "savepoint " : "rollback to ";
        break;
    default: return PACKAGE_INPUT;
    }

    uint8_t sql[sizeof("rollback to ")-1+PACKAGE_MAX_NAME];
    size_t offset=strlen(prefix);
    memcpy(sql,prefix,offset);
    if (bytes) memcpy(sql+offset,name,bytes);
    uint8_t reply;
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'T',sql,(uint32_t)(offset+bytes),
                                        &reply,0,&length);
    if (status==PACKAGE_OK && length) status=PACKAGE_PROTOCOL;
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) wire->close(wire->context);
    return status;
}

static PackageStatus publication(const uint8_t *reply,uint32_t length,
                                 uint8_t expected,PackageResult *result) {
    if (length<2 || reply[0]!=expected) return PACKAGE_PROTOCOL;
    if (reply[1]==0) {
        if (length!=2) return PACKAGE_PROTOCOL;
    } else {
        if (reply[1]!=1 || length<CODE_OFFSET) return PACKAGE_PROTOCOL;
        uint32_t line=get32(reply+2),column=get32(reply+6);
        // ALTER refers to the stored CREATE. Allow the position at EOF.
        if (!line || !column || (uint64_t)(line-1)+(column-1)>MAX_SQL) return PACKAGE_PROTOCOL;
        const uint8_t *code=reply+CODE_OFFSET;
        uint32_t bytes=length-CODE_OFFSET;
        if (!package_code_valid(code,bytes)) return PACKAGE_PROTOCOL;
        result->line=line;
        result->column=column;
        memcpy(result->code,code,bytes);
    }
    result->part=expected;
    result->invalid=reply[1];
    return PACKAGE_OK;
}

PackageStatus package_ddl(const PackageWire *wire,const char *sql,uint32_t size,
                          uint8_t expected_part,PackageResult *result) {
    if (!result) return PACKAGE_INPUT;
    memset(result,0,sizeof(*result));
    const uint8_t *text=(const uint8_t *)sql;
    if (!wire || !wire->exchange || !wire->close ||
        (expected_part!=PACKAGE_SPECIFICATION && expected_part!=PACKAGE_BODY) ||
        !package_sql_valid(sql,size)) return PACKAGE_INPUT;

    uint8_t reply[CODE_OFFSET+PACKAGE_CODE_MAX]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'G',text,size,reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) status=publication(reply,length,expected_part,result);
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) wire->close(wire->context);
    return status;
}
