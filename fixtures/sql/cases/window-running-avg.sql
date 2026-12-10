select name, avg(age) over (order by age) from compat-sql
