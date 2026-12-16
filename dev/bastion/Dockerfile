# SSH bastion for tunnel tests. It is the only service that can reach pg_private.
# Host keys are generated at build time, so they stay stable across restarts.
# PerSourcePenalties is off: the tests probe unknown host keys and kill sessions
# back to back, and OpenSSH 10 would refuse this client for a while after that.
FROM docker.io/library/alpine:3.22

RUN apk add --no-cache openssh-server \
 && ssh-keygen -A \
 && adduser -D -s /bin/sh krust \
 && echo 'krust:krust-dev' | chpasswd \
 && printf '%s\n' \
      'Port 22' \
      'PermitRootLogin no' \
      'PasswordAuthentication yes' \
      'KbdInteractiveAuthentication no' \
      'AllowTcpForwarding yes' \
      'X11Forwarding no' \
      'AuthorizedKeysFile .ssh/authorized_keys' \
      'PerSourcePenalties no' \
      > /etc/ssh/sshd_config

EXPOSE 22
CMD ["/usr/sbin/sshd", "-D", "-e"]
