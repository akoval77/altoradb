select 1 as k, &delta + 10 as amount from dual
union all select 2, 20 from dual
union all select 3, 30 from dual
union all select 4, 40 from dual
union all select 5, 50 from dual
order by 1
