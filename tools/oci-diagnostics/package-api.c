#include "package-api-internal.h"
#include "block-bind.h"
#include "dictionary-define.h"
#include "package-statement.h"
#include "package-plans.h"
#include "sql-shape.h"
#include <iconv.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

struct PackageSession {
    PackageEnvironment *environment;
    PackageSession *next;
    PackageWire wire;
    uint64_t id;
    bool wide;
    void (*dispose)(void *);
    PackageCommand *commands;
};

struct PackageCommand {
    // The allocation list is fixed throughout the handle's lifetime.
    // Only commands allocated on the environment can change owner.
    PackageEnvironment *environment;
    PackageSession *owner;
    PackageCommand *next;
    PackageKind kind;
    SqlBlock block_shape;
    bool release_only; // final description changed and R was refused
    PackageResult result;
    char *pending_sql; // exact UTF-8 retained only until owner selection or reset
    uint32_t pending_bytes;
    union {
        PackageStatement *ddl;
        BlockBindings block;
        DictionaryDefines select;
    } plan;
};

PackageStatus package_environment_create(PackageEnvironment **out,uint16_t port,
                                         int timeout_ms,PackageProfile profile) {
    if (!out || *out || !port || timeout_ms<=0 || !package_profile_valid(profile))
        return PACKAGE_INPUT;
    PackageEnvironment *environment=malloc(sizeof(*environment));
    if (!environment) return PACKAGE_INPUT;
    *environment=(PackageEnvironment){.port=port,.timeout_ms=timeout_ms,.profile=profile};
    *out=environment;
    return PACKAGE_OK;
}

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
    return session && session->id && *session->wire.blocks->session==session->id;
}

static PackageStatus new_command(PackageEnvironment *environment,PackageSession *owner,
                                 PackageCommand **out) {
    if (!out || *out) return PACKAGE_INPUT;
    PackageCommand **head=environment ? &environment->commands : &owner->commands;
    PackageCommand *command=malloc(sizeof(*command));
    if (!command) return PACKAGE_INPUT;
    *command=(PackageCommand){.environment=environment,.owner=owner,.next=*head};
    *head=command;
    *out=command;
    return PACKAGE_OK;
}

PackageStatus package_command_create(PackageSession *session,PackageCommand **out) {
    if (!live(session)) return PACKAGE_INPUT;
    return new_command(NULL,session,out);
}

PackageStatus package_environment_command(PackageEnvironment *environment,PackageCommand **out) {
    if (!environment) return PACKAGE_INPUT;
    return new_command(environment,NULL,out);
}

PackageKind package_command_kind(const PackageCommand *command) {
    if (!command || command->release_only) return PACKAGE_NONE;
    if (!command->owner) return command->environment ? command->kind : PACKAGE_NONE;
    if (!live(command->owner)) return PACKAGE_NONE;
    if (command->kind==PACKAGE_BLOCK && !command->plan.block.plan.id) return PACKAGE_NONE;
    if (command->kind==PACKAGE_SELECT && !command->plan.select.plan.id) return PACKAGE_NONE;
    return command->kind;
}

uint8_t package_command_part(const PackageCommand *command) {
    return package_command_kind(command)==PACKAGE_DDL ? package_describe(command->plan.ddl) : 0;
}

static void clear_sql(char *sql,uint32_t bytes) {
    volatile char *p=sql;
    for (uint32_t i=0;i<bytes;i++) p[i]=0;
    free(sql);
}

static void forget_pending(PackageCommand *command) {
    clear_sql(command->pending_sql,command->pending_bytes);
    command->pending_sql=NULL;
    command->pending_bytes=0;
}

// Local preparations need no R. Discard a live plan only after release,
// transport teardown or loss of the server plan.
static void discard(PackageCommand *command) {
    if (command->kind==PACKAGE_DDL) package_release(command->plan.ddl);
    forget_pending(command);
    command->release_only=false;
    command->block_shape=SBL_NONE;
    command->kind=PACKAGE_NONE;
}

// An unbound preparation belongs to exactly the set of sessions present
// at Prepare. A new login does not disturb any already selected owner.
static void invalidate(PackageEnvironment *environment,PackageSession *ending) {
    for (PackageCommand *p=environment->commands;p;p=p->next) {
        if (!p->owner || p->owner==ending) {
            discard(p);
            p->owner=NULL;
        }
    }
}

PackageStatus package_environment_adopt(PackageEnvironment *environment,PackageSession **out,
                                        const PackageWire *wire,void (*dispose)(void *)) {
    if (!environment) return PACKAGE_INPUT;
    PackageStatus status=package_session_adopt(out,wire,environment->profile,dispose);
    if (status!=PACKAGE_OK) return status;
    (*out)->environment=environment;
    (*out)->next=environment->sessions;
    environment->sessions=*out;
    invalidate(environment,NULL);
    return PACKAGE_OK;
}

// The transport has unlinked its plans. A disconnected handle may stay
// allocated until close, but must never count as another change of logins.
static void end_login(PackageSession *session) {
    if (!session->id) return;
    session->id=0;
    for (PackageCommand *p=session->commands;p;p=p->next) discard(p);
    if (session->environment) invalidate(session->environment,session);
}

static PackageTxResult transaction(PackageSession *session,PackageTxOperation operation,
                                   const char *name,size_t name_bytes) {
    if (!live(session)) return (PackageTxResult){.status=PACKAGE_INPUT};

    // Do not route T through a command. Its diagnostics belong to this
    // operation and must outlive the channel's shared error buffer.
    PackageStatus status=package_transaction(&session->wire,operation,name,name_bytes);
    PackageTxResult result={.status=status};
    if (result.status==PACKAGE_REJECTED) {
        const char *code=session->wire.blocks->error;
        size_t bytes=strlen(code);
        if (bytes<=PACKAGE_CODE_MAX) memcpy(result.code,code,bytes);
        // A journal failure may be reported after writing the commit record.
        result.uncertain=operation==PACKAGE_TX_COMMIT &&
            (!strcmp(code,"JOURNAL_WRITE_FAILED") || !strcmp(code,"JOURNAL_SYNC_FAILED") ||
             !strcmp(code,"RECOVERY_REQUIRED"));
    } else if (result.status==PACKAGE_TRANSPORT || result.status==PACKAGE_PROTOCOL) {
        result.uncertain=1;
        end_login(session);
    }
    return result;
}

PackageTxResult package_session_commit(PackageSession *session) {
    return transaction(session,PACKAGE_TX_COMMIT,NULL,0);
}

PackageTxResult package_session_rollback(PackageSession *session) {
    return transaction(session,PACKAGE_TX_ROLLBACK,NULL,0);
}

PackageTxResult package_session_savepoint(PackageSession *session,const char *name,size_t bytes) {
    return transaction(session,PACKAGE_TX_SAVEPOINT,name,bytes);
}

PackageTxResult package_session_rollback_to(PackageSession *session,const char *name,size_t bytes) {
    return transaction(session,PACKAGE_TX_ROLLBACK_TO,name,bytes);
}

PackageResult package_command_result(const PackageCommand *command) {
    return command ? command->result : (PackageResult){0};
}

static PackageStatus finish(PackageCommand *command,PackageStatus status) {
    if (!command) return status;
    PackageSession *session=command->owner;
    command->result=(PackageResult){0};
    if (status==PACKAGE_REJECTED) {
        // The channel owns only a single transient code, validated by the
        // transport. Copy it even if this exchange forgot the server plan.
        const char *code=session->wire.blocks->error;
        size_t bytes=strlen(code);
        if (bytes<=PACKAGE_CODE_MAX) memcpy(command->result.code,code,bytes);
    } else if (status==PACKAGE_TRANSPORT || status==PACKAGE_PROTOCOL) {
        // The wire has already closed and unlinked block and SELECT plans.
        // Also wipe pending local DDL, including on a failed P, F, X or R.
        end_login(session);
    }
    return status;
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
    if (status!=PACKAGE_OK) return finish(command,status);
    if (command->environment || command->owner) {
        PackageCommand **link=command->environment ? &command->environment->commands
                                                   : &command->owner->commands;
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
    end_login(session);
    if (session->environment) {
        PackageSession **link=&session->environment->sessions;
        while (*link!=session) link=&(*link)->next;
        *link=session->next;
    }
    while (session->commands) {
        PackageCommand *command=session->commands;
        session->commands=command->next;
        command->owner=NULL;
        command->next=NULL;
    }
    free(session);
    *handle=NULL;
}

PackageStatus package_environment_end(PackageEnvironment *environment,PackageSession **handle) {
    if (!environment || !handle || !*handle || (*handle)->environment!=environment)
        return PACKAGE_INPUT;
    package_session_close(handle);
    return PACKAGE_OK;
}

void package_environment_close(PackageEnvironment **handle) {
    if (!handle || !*handle) return;
    PackageEnvironment *environment=*handle;
    while (environment->sessions) {
        PackageSession *session=environment->sessions;
        package_session_close(&session);
    }
    while (environment->commands) {
        PackageCommand *command=environment->commands;
        environment->commands=command->next;
        command->environment=NULL;
        command->next=NULL;
    }
    free(environment);
    *handle=NULL;
}

enum { MAX_UTF8=65536 };

PackageStatus package_command_sql(PackageCommand *command,const void *text,size_t bytes,
                                  PackageSqlHandler handler) {
    if (!command || !text || !bytes || !handler) return PACKAGE_INPUT;
    if (!command->environment && !live(command->owner)) return PACKAGE_INPUT;
    bool wide=command->environment ? command->environment->profile==PACKAGE_UTF16LE
                                   : command->owner->wide;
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
    clear_sql(utf8,length);
    return status;
}

static PackageStatus prepare_unbound(PackageCommand *command,const char *sql,uint32_t bytes,
                                     const DictionaryDescription *projection) {
    char *copy=malloc(bytes);
    if (!copy) return PACKAGE_INPUT;
    PackageDescription description;
    PackageStatus status=package_temporary_description(command->environment,sql,bytes,
                                                       projection,&description,&command->result);
    if (status!=PACKAGE_OK) {
        free(copy);
        return status;
    }
    bool wide=command->environment->profile==PACKAGE_UTF16LE;
    if (projection) {
        status=dictionary_define_defer(&command->plan.select,&description.select,wide);
        if (status!=PACKAGE_OK) {
            free(copy);
            return status;
        }
        command->kind=PACKAGE_SELECT;
    } else {
        command->plan.block=(BlockBindings){.plan.description=description.block,.wide=wide,.pending=true};
        command->kind=PACKAGE_BLOCK;
    }
    memcpy(copy,sql,bytes);
    command->pending_sql=copy;
    command->pending_bytes=bytes;
    return PACKAGE_OK;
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
        command->block_shape=shape.block;
        if (!session) return prepare_unbound(command,sql,length,NULL);
        command->plan.block=(BlockBindings){0};
        PackageStatus status=block_bind_prepare(&command->plan.block,&session->wire,session->id,
                                                sql,length,session->wide);
        if (status==PACKAGE_OK) command->kind=PACKAGE_BLOCK;
        return status;
    }
    if (shape.kind==SK_SELECT) {
        DictionaryDescription projection;
        if (!package_dictionary_select(sql,length,&projection)) return PACKAGE_INPUT;
        if (!session) return prepare_unbound(command,sql,length,&projection);
        command->plan.select=(DictionaryDefines){0};
        PackageStatus status=dictionary_define_prepare(&command->plan.select,&session->wire,
                                                       sql,length,&projection,session->wide);
        if (status==PACKAGE_OK) command->kind=PACKAGE_SELECT;
        return status;
    }
    return PACKAGE_INPUT;
}

PackageStatus package_command_prepare(PackageCommand *command,const void *text,size_t bytes) {
    return package_command_prepare_ex(command,text,bytes,1,PACKAGE_DEFAULT);
}

PackageStatus package_command_prepare_ex(PackageCommand *command,const void *text,size_t bytes,
                                         uint32_t syntax,uint32_t mode) {
    if (!command || (!command->environment && !live(command->owner)))
        return finish(command,PACKAGE_INPUT);
    PackageStatus status=release_plan(command);
    if (status!=PACKAGE_OK) return finish(command,status);
    if (syntax!=1 || mode!=PACKAGE_DEFAULT) return finish(command,PACKAGE_INPUT);
    if (command->environment) {
        unsigned active=0;
        command->owner=NULL;
        for (PackageSession *s=command->environment->sessions;s;s=s->next) {
            if (!live(s)) continue;
            if (++active==2) {
                command->owner=NULL;
                break;
            }
            command->owner=s;
        }
        if (!active) return finish(command,PACKAGE_INPUT);
        if (!command->owner) {
            // The short-lived channel owns its own diagnostics. Never
            // attribute its errors or disconnect to a working session.
            command->result=(PackageResult){0};
            return package_command_sql(command,text,bytes,prepare_utf8);
        }
    }
    status=package_command_sql(command,text,bytes,prepare_utf8);
    finish(command,status);
    if (status!=PACKAGE_OK && command->environment) command->owner=NULL;
    return status;
}

const PackageBlockDescription *package_command_describe(const PackageCommand *command) {
    if (package_command_kind(command)!=PACKAGE_BLOCK) return NULL;
    return block_bind_describe(&command->plan.block);
}

uint16_t package_command_statement_type(const PackageCommand *command) {
    switch (package_command_kind(command)) {
    case PACKAGE_SELECT: return 1;
    case PACKAGE_DDL: return package_ddl_type(command->plan.ddl);
    case PACKAGE_BLOCK:
        if (!package_command_describe(command)) return 0;
        return command->block_shape==SBL_BEGIN ? 8 : 9;
    default: return 0;
    }
}

uint32_t package_command_bind_count(const PackageCommand *command) {
    const PackageBlockDescription *description=package_command_describe(command);
    return description ? description->count : 0;
}

PackageStatus package_command_bind_info(const PackageCommand *command,uint32_t position,
                                        PackageBindInfo *out) {
    const PackageBlockDescription *description=package_command_describe(command);
    if (!out || !description || !position || position>description->count) return PACKAGE_INPUT;
    const PackageSlot *slot=&description->slots[position-1];
    unsigned unit=command->plan.block.wide ? 2u : 1u;
    PackageBindInfo copy={.direction=slot->direction,.width=slot->width};
    // Wire names are validated ASCII. Both profiles share those low bytes.
    for (unsigned i=0;slot->name[i];i++) {
        copy.name[copy.name_bytes]=(uint8_t)slot->name[i];
        copy.name_bytes+=unit;
    }
    *out=copy;
    return PACKAGE_OK;
}

uint32_t package_command_param_count(const PackageCommand *command) {
    if (package_command_kind(command)!=PACKAGE_SELECT) return 0;
    return dictionary_param_count(&command->plan.select);
}

PackageParam *package_command_param_get(const PackageCommand *command,uint32_t position) {
    if (package_command_kind(command)!=PACKAGE_SELECT) return NULL;
    return dictionary_param_get(&command->plan.select,position);
}

const PackageAttributes *package_command_param_attributes(const PackageCommand *command,
                                                          const PackageParam *param) {
    if (package_command_kind(command)!=PACKAGE_SELECT) return NULL;
    return dictionary_param_attributes(&command->plan.select,param);
}

void package_param_free(PackageParam **param) {
    dictionary_param_free(param);
}

PackageStatus package_command_bind_by_pos(PackageCommand *command,uint32_t position,
                                         PackageBindId *id,PackageBuffer buffer) {
    if (package_command_kind(command)!=PACKAGE_BLOCK) return finish(command,PACKAGE_INPUT);
    return finish(command,block_bind_by_pos(&command->plan.block,position,id,buffer));
}

PackageStatus package_command_bind_by_name(PackageCommand *command,const char *name,
                                          PackageBindId *id,PackageBuffer buffer) {
    if (package_command_kind(command)!=PACKAGE_BLOCK) return finish(command,PACKAGE_INPUT);
    return finish(command,block_bind_by_name(&command->plan.block,name,id,buffer));
}

PackageStatus package_command_bind_by_text(PackageCommand *command,const void *name,int32_t bytes,
                                          PackageBindId *id,PackageBuffer buffer) {
    if (!package_command_describe(command) || !name || bytes < -1)
        return finish(command,PACKAGE_INPUT);
    unsigned unit=command->plan.block.wide ? 2u : 1u;
    char ascii[PACKAGE_MAX_NAME+2]; // optional colon, name and NUL
    const uint8_t *p=name;
    unsigned limit=sizeof(ascii);
    if (bytes!=-1) {
        if ((uint32_t)bytes%unit || (uint32_t)bytes>sizeof(ascii)*unit)
            return finish(command,PACKAGE_INPUT);
        limit=(uint32_t)bytes/unit;
    }
    unsigned i=0;
    for (;i<limit;i++,p+=unit) {
        if (*p>127 || (unit==2 && p[1])) return finish(command,PACKAGE_INPUT);
        if (!*p) {
            if (bytes!=-1 && i+1!=limit) return finish(command,PACKAGE_INPUT);
            break;
        }
        ascii[i]=(char)*p;
    }
    // A full span without a NUL cannot fit even with the optional colon.
    if (i==sizeof(ascii)) return finish(command,PACKAGE_INPUT);
    ascii[i]=0;
    // Match only names from the validated P. This enforces the exact wire
    // grammar and reuses the ASCII case folding and one-colon rule.
    return package_command_bind_by_name(command,ascii,id,buffer);
}

PackageStatus package_command_define_by_pos(PackageCommand *command,uint32_t position,
                                           PackageDefineId *id,PackageBuffer buffer,
                                           uint32_t capacity,uint32_t mode) {
    if (package_command_kind(command)!=PACKAGE_SELECT) return finish(command,PACKAGE_INPUT);
    Buffer b={buffer.data,buffer.indicator,buffer.length,buffer.rcode,buffer.type,0};
    return finish(command,dictionary_define_by_pos(&command->plan.select,position,id,b,buffer.bytes,capacity,mode));
}

static bool same_slots(const BlockDescription *a,const BlockDescription *b) {
    if (a->count!=b->count) return false;
    for (uint32_t i=0;i<a->count;i++) {
        const BlockSlot *x=&a->slots[i],*y=&b->slots[i];
        if (x->direction!=y->direction || x->width!=y->width || strcmp(x->name,y->name))
            return false;
    }
    return true;
}

// Register in the command itself, never in a temporary copy. Even a
// different (but valid) kind has a real plan ID which must survive a busy R.
static bool accept_reply(PackageCommand *command,const uint8_t *reply,uint32_t length) {
    if (length<9 || length>PACKAGE_PREPARED_MAX) return false;
    const PackageWire *wire=&command->owner->wire;
    command->release_only=true;
    if (reply[8]==5) {
        BlockBindings *b=&command->plan.block;
        bool expected=command->kind==PACKAGE_BLOCK;
        if (!expected) *b=(BlockBindings){0};
        BlockDescription before=b->plan.description;
        b->plan=(BlockPlan){0};
        b->pending=false;
        command->kind=PACKAGE_BLOCK;
        if (!block_accept(&b->plan,wire,reply,length)) return false;
        command->release_only=!expected || !same_slots(&before,&b->plan.description);
    } else if (reply[8]==1) {
        DictionaryDefines *d=&command->plan.select;
        bool expected=command->kind==PACKAGE_SELECT;
        if (!expected) *d=(DictionaryDefines){0};
        DictionaryDescription before=d->plan.description;
        d->plan=(DictionaryPlan){0};
        d->pending=false;
        command->kind=PACKAGE_SELECT;
        int matches;
        if (!dictionary_accept(&d->plan,wire,reply,length,expected ? &before : NULL,&matches))
            return false;
        command->release_only=!matches;
    } else return false;
    return true;
}

static PackageStatus choose_owner(PackageCommand *command,PackageSession *session,
                                  uint32_t iterations,uint32_t mode) {
    if (!command->environment || !live(session) || session->environment!=command->environment)
        return PACKAGE_INPUT;
    if (command->kind==PACKAGE_DDL) {
        // DDL has no P. Keep the selected owner even on a warning or a
        // server refusal, and the local statement for explicit re-execution.
        if (iterations!=1 || mode!=PACKAGE_DEFAULT) return PACKAGE_INPUT;
        command->owner=session;
        return PACKAGE_OK;
    }
    if (!command->pending_sql) return PACKAGE_INPUT;
    if (command->kind==PACKAGE_BLOCK) {
        if (iterations!=1 || mode!=PACKAGE_DEFAULT || !block_bind_ready(&command->plan.block))
            return PACKAGE_INPUT;
    } else if (iterations || (mode!=PACKAGE_DEFAULT && mode!=PACKAGE_DESCRIBE_ONLY))
        return PACKAGE_INPUT;

    command->owner=session;
    const PackageWire *wire=&session->wire;
    uint8_t reply[PACKAGE_PREPARED_MAX];
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'P',(const uint8_t *)command->pending_sql,
                                        command->pending_bytes,reply,sizeof(reply),&length);
    forget_pending(command);
    if (status==PACKAGE_OK && !accept_reply(command,reply,length)) status=PACKAGE_PROTOCOL;
    if (status!=PACKAGE_OK) {
        if (status==PACKAGE_TRANSPORT || status==PACKAGE_PROTOCOL) wire->close(wire->context);
        discard(command);
        return status;
    }
    if (!command->release_only) return PACKAGE_OK;
    status=release_plan(command);
    return status==PACKAGE_OK ? PACKAGE_INPUT : status;
}

PackageStatus package_command_execute(PackageCommand *command,PackageSession *session,
                                     uint32_t iterations,uint32_t mode) {
    if (!command || !session) return finish(command,PACKAGE_INPUT);
    if (!command->owner) {
        PackageStatus status=choose_owner(command,session,iterations,mode);
        if (status!=PACKAGE_OK) return finish(command,status);
    }
    if (command->owner!=session) return finish(command,PACKAGE_INPUT);
    PackageKind kind=package_command_kind(command);
    if (kind==PACKAGE_SELECT)
        return finish(command,dictionary_define_execute(&command->plan.select,iterations,mode));
    if (iterations!=1 || mode!=PACKAGE_DEFAULT) return finish(command,PACKAGE_INPUT);
    if (kind==PACKAGE_BLOCK)
        return finish(command,block_bind_execute(&command->plan.block,&session->wire,session->id));
    if (kind==PACKAGE_DDL) {
        PackageStatus status=package_execute(command->plan.ddl,&session->wire,session->id,
                                             &command->result);
        // A successful publication already supplied a complete snapshot.
        return status==PACKAGE_OK ? status : finish(command,status);
    }
    return finish(command,PACKAGE_INPUT);
}

PackageFetch package_command_fetch(PackageCommand *command,uint32_t limit,
                                   uint16_t orientation,int32_t offset,uint32_t mode) {
    PackageFetch result={PACKAGE_FETCH_ERROR,PACKAGE_INPUT};
    if (package_command_kind(command)==PACKAGE_SELECT)
        result=dictionary_define_fetch(&command->plan.select,limit,orientation,offset,mode);
    finish(command,result.status);
    return result;
}

uint32_t package_command_rows_fetched(const PackageCommand *command) {
    return package_command_kind(command)==PACKAGE_SELECT ? command->plan.select.fetched : 0;
}

uint32_t package_command_row_count(const PackageCommand *command) {
    return package_command_kind(command)==PACKAGE_SELECT ? command->plan.select.total : 0;
}

PackageStatus package_command_close_cursor(PackageCommand *command) {
    if (package_command_kind(command)!=PACKAGE_SELECT || !command->plan.select.plan.cursor)
        return finish(command,PACKAGE_INPUT);
    return package_command_execute(command,command->owner,0,PACKAGE_DESCRIBE_ONLY);
}
