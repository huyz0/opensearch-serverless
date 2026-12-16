select name, ntile(2) over (order by age) from compat-sql
