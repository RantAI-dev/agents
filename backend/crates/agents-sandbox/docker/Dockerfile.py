FROM python:3.12-slim
ENV MPLBACKEND=Agg PYTHONDONTWRITEBYTECODE=1 MPLCONFIGDIR=/tmp/mpl
RUN pip install --no-cache-dir numpy matplotlib pillow
USER 65532:65532
WORKDIR /work
