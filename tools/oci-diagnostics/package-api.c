#include "package-api-internal.h"
#include "block-bind.h"
#include "dictionary-define.h"
#include "package-statement.h"
#include "sql-shape.h"
#include <iconv.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

struct PackageSession {
    PackageWire wire;
    uint64_t id;
    bool wide;
    void (*dispose)(void *);
    PackageCommand *commands;
};

struct PackageCommand {
    PackageSession *owner;
    PackageCommand *next;
    PackageKind kind;
    union {
        PackageStatement *ddl;
        BlockBindings block;
        DictionaryDefines select;
    } plan;
};

PackageStatus package_session_adopt(PackageSession **out,const PackageWire *wire,
                                    PackageProfile profile,void (*dispose)(void *)) {
    if (!out || *out || !package_profile_valid(profile) || !dispose ||
        !wire || !wire->exchange || !wire->close || !wire->blocks) return PACKAGE_INPUT;
    const BlockSession *blocks=wire->blocks;
    if (blocks->context!=wire->context || !blocks->session || !*blocks->session ||
        !blocks->error || blocks->plans || blocks->dictionary) return PACKAGE_INPUT;
    PackageSession *session=malloc(sizeof(*session));
    if (!session) return PACKAGE_INPUT;
    *session=(PackageSession){.wire=*wire,.id=*blocks->session,
                              .wide=profile==PACKAGE_UTF16LE,.dispose=dispose};
    *out=session;
    return PACKAGE_OK;
}

static bool live(const PackageSession *session) {
    return session && *session->wire.blocks->session==session->id;
}

PackageStatus package_command_create(PackageSession *session,PackageCommand **out) {
    if (!live(session) || !out || *out) return PACKAGE_INPUT;
    PackageCommand *command=malloc(sizeof(*command));
    if (!command) return PACKAGE_INPUT;
    *command=(PackageCommand){.owner=session,.next=session->commands};
    session->commands=command;
    *out=command;
    return PACKAGE_OK;
}

PackageKind package_command_kind(const PackageCommand *command) {
    if (!command || !live(command->owner)) return PACKAGE_NONE;
    if (command->kind==PACKAGE_BLOCK && !command->plan.block.plan.id) return PACKAGE_NONE;
    if (command->kind==PACKAGE_SELECT && !command->plan.select.plan.id) return PACKAGE_NONE;
    return command->kind;
}

uint8_t package_command_part(const PackageCommand *command) {
    return package_command_kind(command)==PACKAGE_DDL ? package_describe(command->plan.ddl) : 0;
}

// Only after R, transport teardown or loss of the server plan. Local DDL
// owns its SQL independently of the wire's block and dictionary lists.
static void discard(PackageCommand *command) {
    if (command->kind==PACKAGE_DDL) package_release(command->plan.ddl);
    command->kind=PACKAGE_NONE;
}

static PackageStatus release_plan(PackageCommand *command) {
    PackageStatus status=PACKAGE_OK;
    if (command->kind==PACKAGE_BLOCK && command->plan.block.plan.id) {
        PackageSession *session=command->owner;
        status=block_bind_release(&command->plan.block,&session->wire,session->id);
        if (command->plan.block.plan.id) return status;
    } else if (command->kind==PACKAGE_SELECT && command->plan.select.plan.id) {
        status=dictionary_define_release(&command->plan.select);
        if (command->plan.select.plan.id) return status;
    }
    discard(command);
    return status;
}

PackageStatus package_command_free(PackageCommand **handle) {
    if (!handle || !*handle) return PACKAGE_INPUT;
    PackageCommand *command=*handle;
    PackageStatus status=release_plan(command);
    if (status!=PACKAGE_OK) return status;
    if (command->owner) {
        PackageCommand **link=&command->owner->commands;
        while (*link!=command) link=&(*link)->next;
        *link=command->next;
    }
    free(command);
    *handle=NULL;
    return PACKAGE_OK;
}

void package_session_close(PackageSession **handle) {
    if (!handle || !*handle) return;
    PackageSession *session=*handle;
    session->dispose(session->wire.context);
    while (session->commands) {
        PackageCommand *command=session->commands;
        session->commands=command->next;
        discard(command);
        command->owner=NULL;
        command->next=NULL;
    }
    free(session);
    *handle=NULL;
}

enum { MAX_UTF8=65536 };

PackageStatus package_command_sql(PackageCommand *command,const void *text,size_t bytes,
                                  PackageSqlHandler handler) {
    if (!command || !live(command->owner) || !text || !bytes || !handler) return PACKAGE_INPUT;
    bool wide=command->owner->wide;
    // Even ASCII needs one UTF-8 byte per input code unit. Check the
    // source bound before examining the span, and the output bound in iconv.
    if (bytes>(wide ? 2u : 1u)*MAX_UTF8 || (wide && bytes%2) ||
        (!wide && memchr(text,0x98,bytes))) return PACKAGE_INPUT;
    iconv_t converter=iconv_open("UTF-8",wide ? "UTF-16LE" : "CP1251");
    if (converter==(iconv_t)-1) return PACKAGE_INPUT;
    char *utf8=malloc(MAX_UTF8);
    if (!utf8) {
        iconv_close(converter);
        return PACKAGE_INPUT;
    }
    char *source=(char *)text,*dest=utf8;
    size_t remaining=MAX_UTF8;
    size_t result=iconv(converter,&source,&bytes,&dest,&remaining);
    iconv_close(converter);
    uint32_t length=MAX_UTF8-remaining;
    PackageStatus status=PACKAGE_INPUT;
    if (!result && !bytes && package_sql_valid(utf8,length))
        status=handler(command,utf8,length);

    // A failed conversion may already have copied part of the SQL.
    volatile char *p=utf8;
    for (uint32_t i=0;i<length;i++) p[i]=0;
    free(utf8);
    return status;
}

static PackageStatus prepare_utf8(PackageCommand *command,const char *sql,uint32_t length) {
    PackageSession *session=command->owner;
    SqlShape shape=sql_shape(sql,length);
    if (shape.kind==SK_DDL) {
        // package_prepare delegates the header to sql_package_part_v12,
        // including the distinction between PACKAGE BODY and schema BODY.
        PackageStatement *ddl=package_prepare(sql,length);
        if (!ddl) return PACKAGE_INPUT;
        command->plan.ddl=ddl;
        command->kind=PACKAGE_DDL;
        return PACKAGE_OK;
    }
    if (shape.kind==SK_PLSQL) {
        command->plan.block=(BlockBindings){0};
        PackageStatus status=block_bind_prepare(&command->plan.block,&session->wire,session->id,
                                                sql,length,session->wide);
        if (status==PACKAGE_OK) command->kind=PACKAGE_BLOCK;
        return status;
    }
    if (shape.kind==SK_SELECT) {
        DictionaryDescription projection;
        if (!package_dictionary_select(sql,length,&projection)) return PACKAGE_INPUT;
        command->plan.select=(DictionaryDefines){0};
        PackageStatus status=dictionary_define_prepare(&command->plan.select,&session->wire,
                                                       sql,length,&projection,session->wide);
        if (status==PACKAGE_OK) command->kind=PACKAGE_SELECT;
        return status;
    }
    return PACKAGE_INPUT;
}

PackageStatus package_command_prepare(PackageCommand *command,const void *text,size_t bytes) {
    if (!command || !live(command->owner)) return PACKAGE_INPUT;
    PackageStatus status=release_plan(command);
    if (status!=PACKAGE_OK) return status;
    return package_command_sql(command,text,bytes,prepare_utf8);
}
