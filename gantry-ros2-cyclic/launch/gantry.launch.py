from launch import LaunchDescription
from launch.actions import ExecuteProcess, RegisterEventHandler, TimerAction
from launch.event_handlers import OnProcessStart
from launch.substitutions import LaunchConfiguration
from launch_ros.actions import Node
from launch.actions import DeclareLaunchArgument
from ament_index_python.packages import get_package_share_directory


def generate_launch_description():
    config = LaunchConfiguration("config")
    node = Node(
        package="gantry_ros2_cyclic",
        executable="gantry_ros2_node",
        name="gantry",
        output="screen",
        parameters=[config],
    )
    # The node owns the driver only while active. Configuring validates the
    # configuration; activation acquires the cross-process driver lease.
    configure = ExecuteProcess(
        cmd=["ros2", "lifecycle", "set", "/gantry", "configure"],
        output="screen",
    )
    activate = ExecuteProcess(
        cmd=["ros2", "lifecycle", "set", "/gantry", "activate"],
        output="screen",
    )
    return LaunchDescription([
        DeclareLaunchArgument(
            "config",
            default_value=get_package_share_directory("gantry_ros2_cyclic")
            + "/config/gantry.yaml",
        ),
        node,
        RegisterEventHandler(
            OnProcessStart(target_action=node, on_start=[
                TimerAction(period=1.0, actions=[configure]),
                TimerAction(period=2.0, actions=[activate]),
            ])
        ),
    ])
