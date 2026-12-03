FROM python:3.12-slim
WORKDIR /stub
# The stub runs as the invoking host uid (issue #4832 L1); COPY preserves the
# source mode, which can be 0600 on developer hosts, so force readable mode.
COPY --chmod=0644 server.py /stub/server.py
ENTRYPOINT ["python", "/stub/server.py"]
