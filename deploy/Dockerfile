FROM python:3.12-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /usr/sbin/nologin scribe \
    && mkdir -p /var/lib/anvil-scribe /etc/anvil-scribe \
    && chown 1000:1000 /var/lib/anvil-scribe

WORKDIR /app
COPY server /app/server
RUN pip install --no-cache-dir --no-deps /app/server

USER 1000:1000
ENTRYPOINT ["anvil-scribe-server"]
