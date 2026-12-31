select cast(-12.305 as number(5,2)) as amount,
       to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') as posted,
       cast(null as number(5,2)) as empty_amount,
       cast(null as date) as empty_date
from dual
