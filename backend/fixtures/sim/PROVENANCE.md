# Fixture provenance

The Octopus, InfluxDB and FoxESS replay fixtures preserve captured response and
state shapes with identifying values replaced. Site IDs and event identifiers
are synthetic. Timestamps, measurements and scheduling values are retained
where needed to reproduce replay and calibration behaviour. The simulator
policy in `sites.toml.fixture` is synthetic.
