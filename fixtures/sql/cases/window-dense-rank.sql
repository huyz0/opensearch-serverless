select name, dense_rank() over (order by age desc) from compat-sql
