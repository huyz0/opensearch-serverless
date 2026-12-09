select name, row_number() over (order by age) from compat-sql
