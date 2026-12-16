select name, count(*) over (order by age) from compat-sql
