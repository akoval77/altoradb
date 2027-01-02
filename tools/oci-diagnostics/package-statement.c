#include "package-statement.h"
#include "sql-shape.h"
#include "sql-token.h"
#include <stdlib.h>
#include <string.h>

struct PackageStatement {
    PackageWire owner;
    uint64_t session;
    uint32_t size;
    uint8_t part;
    uint16_t type;
    char pending_sql[];
};

PackageStatement *package_prepare(const char *sql,uint32_t size) {
    if (!package_sql_valid(sql,size)) return NULL;
    uint8_t part=sql_package_part_v12(sql,size);
    if (!part) return NULL;
    PackageStatement *s=malloc(sizeof(*s)+size);
    if (!s) return NULL;
    s->session=0;
    s->size=size;
    s->part=part;
    const char *cursor=sql;
    s->type=is(scan_token(&cursor,sql+size,true),"ALTER") ? 7 : 5;
    memcpy(s->pending_sql,sql,size);
    return s;
}

uint8_t package_describe(const PackageStatement *s) {
    return s ? s->part : 0;
}

uint16_t package_ddl_type(const PackageStatement *s) {
    return s && s->part ? s->type : 0;
}

PackageStatus package_execute(PackageStatement *s,const PackageWire *wire,
                              uint64_t session,PackageResult *result) {
    if (!result) return PACKAGE_INPUT;
    memset(result,0,sizeof(*result));
    if (!s || !s->part || !session || !wire || !wire->exchange || !wire->close) return PACKAGE_INPUT;
    if (!s->session) {
        s->owner=*wire;
        s->session=session;
    } else if (s->session!=session || s->owner.context!=wire->context ||
               s->owner.exchange!=wire->exchange || s->owner.close!=wire->close) {
        return PACKAGE_INPUT;
    }
    PackageStatus status=package_ddl(&s->owner,s->pending_sql,s->size,s->part,result);
    // An uncertain outcome must not be retried, even on a new connection.
    if (status==PACKAGE_TRANSPORT || status==PACKAGE_PROTOCOL) s->part=0;
    return status;
}

void package_release(PackageStatement *s) {
    if (!s) return;
    volatile char *p=s->pending_sql;
    for (uint32_t i=0;i<s->size;i++) p[i]=0;
    free(s);
}
