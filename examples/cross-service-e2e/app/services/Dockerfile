FROM python:3.12-slim
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1
WORKDIR /srv
COPY requirements.txt .
RUN pip install -r requirements.txt
COPY shopkit ./shopkit
RUN useradd --system --no-create-home shopkit
USER shopkit
EXPOSE 8000
# Every service runs this image; compose overrides `command` per service.
CMD ["uvicorn", "shopkit.identity:app", "--host", "0.0.0.0", "--port", "8000", "--no-access-log"]
