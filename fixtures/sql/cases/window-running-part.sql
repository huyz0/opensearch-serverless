select name, city, sum(age) over (partition by city order by age) from compat-sql
