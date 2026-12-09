select name, sum(age) over (partition by city) from compat-sql
