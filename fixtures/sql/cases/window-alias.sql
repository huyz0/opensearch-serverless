select name, rank() over (order by age) as r from compat-sql
