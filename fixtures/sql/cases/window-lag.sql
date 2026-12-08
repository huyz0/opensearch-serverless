select name, lag(age) over (order by age) from compat-sql
