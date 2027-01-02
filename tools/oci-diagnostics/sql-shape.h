#ifndef ALTORA_SQL_SHAPE_H
#define ALTORA_SQL_SHAPE_H
#include <stddef.h>
#include <stdint.h>

// Append-only trace codes. build.py derives the report's fixed labels here.
typedef enum {
    SK_NONE=0, SK_SELECT=1, SK_ALTER_SESSION=2, SK_PLSQL=3, SK_CALL=4,
    SK_DML=5, SK_DDL=6, SK_TRANSACTION=7, SK_WITH=8, SK_OTHER=9
} SqlKind;
typedef enum {
    SO_NONE=0, SO_DUAL=1, SO_OTHER=2, SO_DICTIONARY=3, SO_NLS=4,
    SO_V_VERSION=5, SO_V_INSTANCE=6, SO_V_DATABASE=7, SO_V_SESSION=8,
    SO_V_PARAMETER=9, SO_V_DYNAMIC=10, SO_PRODUCT_VERSION=11,
    SO_GLOBAL_NAME=12, SO_SESSION_INFO=13
} SqlObject;
typedef enum {
    SF_NONE=0, SF_USER=1, SF_SYS_CONTEXT=2, SF_SYSDATE=3, SF_USERENV=4,
    SF_UID=5, SF_SYSTIMESTAMP=6, SF_CURRENT_DATE=7, SF_CURRENT_TIMESTAMP=8,
    SF_DBTIMEZONE=9, SF_SESSIONTIMEZONE=10, SF_ORA_DATABASE_NAME=11,
    SF_DBMS_APPLICATION_INFO=12, SF_DBMS_SESSION=13, SF_DBMS_UTILITY=14,
    SF_DBMS_OUTPUT=15, SF_TO_CHAR=16, SF_COUNT=17
} SqlFunction;

typedef enum {
    SBL_NONE=0, SBL_BEGIN=1, SBL_DECLARE=2
} SqlBlock;
typedef enum {
    SA_NONE=0, SA_UNKNOWN=1, SA_NULL=2, SA_BIND_ASSIGN=3, SA_LOCAL_ASSIGN=4,
    SA_CALL=5, SA_SELECT_INTO=6, SA_CONTROL=7, SA_OTHER=8
} SqlAction;
typedef enum {
    SR_NONE=0, SR_DBMS_OUTPUT_ENABLE=1, SR_DBMS_OUTPUT_DISABLE=2,
    SR_DBMS_OUTPUT_GET_LINE=3, SR_DBMS_OUTPUT_GET_LINES=4,
    SR_DBMS_APPLICATION_INFO_SET_MODULE=5, SR_DBMS_APPLICATION_INFO_SET_ACTION=6,
    SR_DBMS_APPLICATION_INFO_SET_CLIENT_INFO=7, SR_DBMS_SESSION_SET_IDENTIFIER=8,
    SR_DBMS_SESSION_CLEAR_IDENTIFIER=9, SR_DBMS_UTILITY_NAME_RESOLVE=10,
    SR_DBMS_SQL_PARSE=11, SR_DBMS_TRANSACTION_LOCAL_TRANSACTION_ID=12
} SqlRoutine;

// Packed into features to fit the bounded trace record.
typedef enum {
    RHS_NONE=0, RHS_UNKNOWN=1, RHS_BIND=2, RHS_CONSTANT=3,
    RHS_BUILTIN=4, RHS_CALL=5, RHS_OTHER=6
} SqlRhs;
typedef enum {
    SQ_NONE=0, SQ_SIMPLE=1, SQ_QUALIFIED=2, SQ_SYS=3
} SqlQualification;
enum {
    SQL_QUAL_SHIFT=3, SQL_ARGS_SHIFT=5, SQL_NAMED=128,
    SQL_HANDLER=256, SQL_MULTIPLE=512
};

// Only these commands have a direct v6 operation without a prepared plan.
typedef enum {
    SD_NONE, SD_CREATE_TABLE, SD_DROP_TABLE, SD_COMMIT, SD_ROLLBACK, SD_SAVEPOINT
} SqlDirect;

typedef struct {
    SqlKind kind;
    SqlDirect direct;
    SqlObject obj;
    SqlFunction func;
    uint32_t block, action, routine, binds, features;
} SqlShape;

// Only the validated local UTF-8 copy, with its exact length in bytes.
SqlShape sql_shape(const char *text,size_t length);
// Separate v12 routing hint, never a diagnostic trace code.
// 0 for other commands, 1 for a specification, 2 for a body.
uint8_t sql_package_part_v12(const char *text,size_t length);
#endif
