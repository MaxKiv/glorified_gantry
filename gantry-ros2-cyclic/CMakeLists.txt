cmake_minimum_required(VERSION 3.16)
project(gantry_ros2_cyclic)

if(CMAKE_COMPILER_IS_GNUCXX OR CMAKE_CXX_COMPILER_ID MATCHES "Clang")
  add_compile_options(-Wall -Wextra -Wpedantic)
endif()

find_package(ament_cmake REQUIRED)
find_package(rclcpp REQUIRED)
find_package(rclcpp_lifecycle REQUIRED)
find_package(lifecycle_msgs REQUIRED)
find_package(sensor_msgs REQUIRED)
find_package(std_msgs REQUIRED)
find_package(std_srvs REQUIRED)

# The driver, lifecycle ownership lease and cyclic watchdog live in the Rust
# motor-controller crate. Only this narrow C ABI crosses into C++.
set(WORKSPACE_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/..")
set(RUST_LIBRARY "${CMAKE_CURRENT_BINARY_DIR}/libmotor_controller.a")
add_custom_command(
  OUTPUT "${RUST_LIBRARY}"
  COMMAND cargo build --release --manifest-path "${WORKSPACE_ROOT}/Cargo.toml" -p motor-controller
  COMMAND ${CMAKE_COMMAND} -E copy "${WORKSPACE_ROOT}/target/release/libmotor_controller.a" "${RUST_LIBRARY}"
  DEPENDS
    "${WORKSPACE_ROOT}/motor-controller/Cargo.toml"
    "${WORKSPACE_ROOT}/Cargo.toml"
    "${WORKSPACE_ROOT}/motor-controller/src/lib.rs"
    "${WORKSPACE_ROOT}/motor-controller/src/embedded.rs"
    "${WORKSPACE_ROOT}/motor-controller/src/ffi.rs"
    "${WORKSPACE_ROOT}/motor-controller/src/lifecycle.rs"
  COMMENT "Building motor-controller static library"
  VERBATIM)
add_custom_target(motor_controller_rust ALL DEPENDS "${RUST_LIBRARY}")

add_executable(gantry_ros2_node src/gantry_node.cpp)
add_dependencies(gantry_ros2_node motor_controller_rust)
target_include_directories(gantry_ros2_node PRIVATE include)
target_link_libraries(gantry_ros2_node
  "${RUST_LIBRARY}"
  pthread dl m rt util)
ament_target_dependencies(gantry_ros2_node
  rclcpp rclcpp_lifecycle lifecycle_msgs sensor_msgs std_msgs std_srvs)

install(TARGETS gantry_ros2_node
  DESTINATION lib/${PROJECT_NAME})
install(DIRECTORY launch config
  DESTINATION share/${PROJECT_NAME})

ament_package()
