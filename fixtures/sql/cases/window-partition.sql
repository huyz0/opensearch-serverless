select name, city, rank() over (partition by city order by age) from compat-sql
