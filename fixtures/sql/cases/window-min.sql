select name, min(age) over (partition by city) from compat-sql
