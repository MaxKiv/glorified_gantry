help:
    @just --list

# Enable CAN interface
setup-can:
    sudo ip link set can0 up type can bitrate 1000000
    sudo ip link set can0 txqueuelen 1000
    sudo ip link set up can0

# Clean project build artifacts
clean:
    cargo clean

# Check if project compiles
check:
    cargo check

# Run a CANopen sniffer (e.g. `just snif` for can0 or `just snif vcan0`)
snif interface="can0":
    cargo run -p gantry-sniffer -- --interface {{interface}}

# Show the current canbus load
show-can-load:
    canbusload can0@1000000 -rbtscv

spam-can:
    for i in {0..1000}; do cansend can0 123#DEADBEEF; done

# Create a virtual CAN interface for the simulator
setup-vcan:
    sudo modprobe vcan
    sudo ip link add dev vcan0 type vcan || true
    sudo ip link set up vcan0

# Run the Nanotec PD4-C6018 CANopen simulator
simulate:
    cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1

# Run the simulator protocol test-suite
test-sim:
    cargo test -p nanotec-pd4-sim
