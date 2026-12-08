select city, stddev_samp(age), var_pop(age) from compat-sql group by city
