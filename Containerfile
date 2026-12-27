FROM docker.io/library/ubuntu:24.04

ARG TARGETPLATFORM

RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libasound2t64 libssl3t64 libgcc-s1 && rm -rf /var/lib/apt/lists/*

COPY --chmod=0755 $TARGETPLATFORM/dg-lab-music /usr/local/bin/dg-lab-music

USER 65532:65532

ENTRYPOINT ["/usr/local/bin/dg-lab-music"]
