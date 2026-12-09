select name, count(*) over (partition by city) from compat-sql
