#ifndef ALTORA_PACKAGE_DICTIONARY_QUERIES_H
#define ALTORA_PACKAGE_DICTIONARY_QUERIES_H

#include "dictionary-projections.h"
#include <stddef.h>

enum { SOURCE_BYTES=65536 };

typedef struct {
    const char *name,*user,*all;
} Query;

static const Query queries[]={
    [OBJECTS]={"OBJECTS",
        "select schema_name,object_name,object_type,status from user_objects order by object_type",
        "select owner,object_name,object_type,status from sys.all_objects order by object_type"},
    [SOURCE]={"SOURCE",
        "select * from user_source where name='STOCK_SEARCH'",
        "select * from sys.all_source where name='STOCK_SEARCH'"},
    [ERRORS]={"ERRORS","select * from user_errors","select * from sys.all_errors"},
    [PROCEDURES]={"PROCEDURES","select * from user_procedures order by procedure_name",
        "select * from sys.all_procedures order by procedure_name"},
    [ARGUMENTS]={"ARGUMENTS","select * from user_arguments","select * from sys.all_arguments"},
    [OBJECT_TYPE]={"OBJECT_TYPE","select object_type from user_objects",NULL}
};

static const char body_sql[]="select * from user_source where type='PACKAGE BODY' order by line";

#endif
