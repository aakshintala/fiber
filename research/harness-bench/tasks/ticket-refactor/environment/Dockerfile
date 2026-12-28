FROM python:3.12-slim
RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY app/ /app/
COPY eval-check /usr/local/bin/eval-check
COPY visible.py /opt/eval-visible.py
RUN chmod 755 /usr/local/bin/eval-check
