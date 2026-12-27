FROM ubuntu:24.04

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        iproute2 \
        iputils-ping \
        iptables \
        musl \
        procps \
        python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 1001 -s /bin/sh user_a \
    && useradd -m -u 1002 -s /bin/sh user_b

WORKDIR /work
