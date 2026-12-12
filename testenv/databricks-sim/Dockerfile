# Local Databricks stand-in for testenv (see README.md). Python stdlib HTTP server + DuckDB.
FROM python:3.12-slim
RUN pip install --no-cache-dir duckdb==2.0.1
WORKDIR /app
COPY server.py sim.json ./
COPY seed ./seed
EXPOSE 8080
USER nobody
CMD ["python", "server.py", "--host", "0.0.0.0", "--port", "8080"]
