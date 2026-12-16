select name, count(age) over (order by city) from compat-sql
