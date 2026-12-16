select name, city, count(*) over (order by city) from compat-sql
