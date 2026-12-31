# Zrzur image — uses locally built base (never ghcr.io/stoatchat/base).
# Requires: docker build -t zrzur/base:local -f Dockerfile .  (from backend/)
FROM zrzur/base:local AS builder

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=builder /home/rust/src/target/release/revolt-activities ./
COPY LICENSE /licenses/LICENSE

# only its own values: ACTIVITIES_ADDRESS, ACTIVITIES_API, ACTIVITIES_KEY (and ACTIVITIES_PORT).
# The app in a browser shows activities in a frame: ACTIVITIES_APPS names its origins, with commas
# ("https://app.example.com"). Without it activities open in the desktop app only.
# How much activities of bots may load: ACTIVITIES_FILE_MB (one file, 200), ACTIVITIES_PERSON_MB
# (a person in one activity in an hour, 1024), ACTIVITIES_APP_GB (one activity in an hour, 20) and
# ACTIVITIES_HOST_GB (all of them together in an hour; no limit unless set). For a server that pays
# for traffic or has 1 Gbit/s (450 GB an hour), set the last one.
# Large games: raise ACTIVITIES_APP_GB. One session gets a quarter of it at most, so with 20 a room has
# 5 GB an hour: 25 people who load a game of 300 MB need 7.5, so at least 30 for one such room, more for several.
# Give it no other secret and a network of its own with the API (proposal 0067, 7).
EXPOSE 14710
USER nonroot
CMD ["./revolt-activities"]
