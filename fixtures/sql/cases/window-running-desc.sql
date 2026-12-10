select name, sum(age) over (order by age desc) from compat-sql
