# Zrzur image — uses locally built base (never ghcr.io/stoatchat/base).
# Requires: docker build -t zrzur/base:local -f Dockerfile .  (from backend/)
FROM zrzur/base:local AS builder

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=builder /home/rust/src/target/release/revolt-activities ./
COPY LICENSE /licenses/LICENSE

# only its own values: ACTIVITIES_ADDRESS, ACTIVITIES_API, ACTIVITIES_KEY (and ACTIVITIES_PORT).
# How much activities of bots may load: ACTIVITIES_FILE_MB (one file, 200), ACTIVITIES_PERSON_MB
# (a person in one activity in an hour, 1024), ACTIVITIES_APP_GB (one activity in an hour, 20) and
# ACTIVITIES_HOST_GB (all of them together in an hour; no limit unless set). For a server that pays
# for traffic or has 1 Gbit/s (450 GB an hour), set the last one.
# Give it no other secret and a network of its own with the API (proposal 0067, 7).
EXPOSE 14710
USER nonroot
CMD ["./revolt-activities"]
