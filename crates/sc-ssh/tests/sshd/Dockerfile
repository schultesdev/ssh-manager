# Throwaway sshd for the integration tests. Never use this image elsewhere:
# the account tester has the fixed password "secret".
FROM alpine:3
RUN apk add --no-cache openssh socat \
    && adduser -D -s /bin/sh tester \
    && echo "tester:secret" | chpasswd
COPY sshd_config /etc/ssh/sshd_config
COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh
EXPOSE 22
ENTRYPOINT ["/entrypoint.sh"]
