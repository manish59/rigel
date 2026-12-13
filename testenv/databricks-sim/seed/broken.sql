-- The same pipeline with one defect per requirement, so each OQ/PQ check has a failing case:
-- a duplicate batch, a null mandatory value, a blank created_by, a row lost between raw and
-- curated today, and a load that is two days old.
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

INSERT INTO gxp.mes.batch_records
SELECT batch_id, product_code, 'qa.reviewer', now() - INTERVAL 50 HOURS,
       'etl-sp', now() - INTERVAL 49 HOURS, load_date, now() - INTERVAL 48 HOURS
FROM gxp.raw.batch_records WHERE batch_id <> 'B-00200';          -- lost row: recon off by 1
UPDATE gxp.mes.batch_records SET batch_id = 'B-00001' WHERE batch_id = 'B-00002';  -- duplicate
UPDATE gxp.mes.batch_records SET released_by = NULL WHERE batch_id = 'B-00003';    -- null
UPDATE gxp.mes.batch_records SET created_by = '' WHERE batch_id = 'B-00004';       -- no audit
