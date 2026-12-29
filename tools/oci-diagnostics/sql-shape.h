#ifndef ALTORA_SQL_SHAPE_H
#define ALTORA_SQL_SHAPE_H
#include <stddef.h>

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

typedef struct {
    SqlKind kind;
    SqlObject obj;
    SqlFunction func;
} SqlShape;

// Only the validated local ASCII copy, with its exact length in bytes.
SqlShape sql_shape(const char *text,size_t length);
#endif
