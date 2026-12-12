-- A GxP batch-records pipeline that meets every requirement of
-- examples/validation-databricks: raw -> curated, no duplicates, no nulls, audit columns,
-- today's load reconciled, loaded within the last hour. Dates are relative to "now".
CREATE SCHEMA gxp.raw;
CREATE SCHEMA gxp.mes;

CREATE TABLE gxp.raw.batch_records (
  batch_id VARCHAR, product_code VARCHAR, load_date DATE
);
CREATE TABLE gxp.mes.batch_records (
  batch_id VARCHAR, product_code VARCHAR, released_by VARCHAR, released_at TIMESTAMP,
  created_by VARCHAR, created_at TIMESTAMP, load_date DATE, loaded_at TIMESTAMP
);

INSERT INTO gxp.raw.batch_records
SELECT 'B-' || lpad(i::VARCHAR, 5, '0'), 'P-' || (i % 7), current_date
FROM range(1, 201) t(i);
INSERT INTO gxp.raw.batch_records
SELECT 'B-OLD-' || i, 'P-1', current_date - 1 FROM range(1, 51) t(i);

INSERT INTO gxp.mes.batch_records
SELECT batch_id, product_code, 'qa.reviewer', now() - INTERVAL 2 HOURS,
       'etl-sp', now() - INTERVAL 1 HOURS, load_date, now() - INTERVAL 30 MINUTES
FROM gxp.raw.batch_records;
