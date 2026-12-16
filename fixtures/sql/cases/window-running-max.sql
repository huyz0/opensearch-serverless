select name, max(age) over (order by age desc) from compat-sql
