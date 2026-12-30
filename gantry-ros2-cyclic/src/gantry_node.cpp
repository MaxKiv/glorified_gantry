#include <memory>
#include <string>
#include <vector>

#include "gantry_ros2_cyclic/driver.h"
#include "lifecycle_msgs/msg/state.hpp"
#include "rclcpp/rclcpp.hpp"
#include "rclcpp_lifecycle/lifecycle_node.hpp"
#include "rclcpp_lifecycle/lifecycle_publisher.hpp"
#include "sensor_msgs/msg/joint_state.hpp"
#include "std_msgs/msg/float64_multi_array.hpp"
#include "std_srvs/srv/trigger.hpp"

using LifecycleCallbackReturn =
    rclcpp_lifecycle::node_interfaces::LifecycleNodeInterface::CallbackReturn;

class GantryNode : public rclcpp_lifecycle::LifecycleNode {
 public:
  explicit GantryNode(const rclcpp::NodeOptions &options)
      : rclcpp_lifecycle::LifecycleNode("gantry", options) {}

  ~GantryNode() override {
    if (session_ != nullptr) {
      mc_session_stop(session_);
      mc_session_destroy(session_);
    }
  }

 protected:
  LifecycleCallbackReturn on_configure(
      const rclcpp_lifecycle::State &) override {
    interface_ = declare_parameter<std::string>("can_interface", "vcan0");
    profile_ = declare_parameter<std::string>("profile", "test");
    mode_name_ = declare_parameter<std::string>("control_mode", "position");
    owner_ = declare_parameter<std::string>("owner", "gantry-ros2-cyclic");
    watchdog_ms_ = declare_parameter<int64_t>("watchdog_ms", 500);
    joint_names_ =
        declare_parameter<std::vector<std::string>>("joint_names", {"x", "y", "z"});

    if (joint_names_.size() != 3) {
      RCLCPP_ERROR(get_logger(), "joint_names must contain exactly three names");
      return LifecycleCallbackReturn::FAILURE;
    }
    if (watchdog_ms_ <= 0) {
      RCLCPP_ERROR(get_logger(), "watchdog_ms must be greater than zero");
      return LifecycleCallbackReturn::FAILURE;
    }
    if (mode_name_ == "position") {
      mode_ = 0;
    } else if (mode_name_ == "velocity") {
      mode_ = 1;
    } else if (mode_name_ == "effort") {
      mode_ = 2;
    } else {
      RCLCPP_ERROR(get_logger(),
                   "control_mode must be position, velocity or effort");
      return LifecycleCallbackReturn::FAILURE;
    }
    if (profile_ != "test" && profile_ != "demo") {
      RCLCPP_ERROR(get_logger(), "profile must be test or demo");
      return LifecycleCallbackReturn::FAILURE;
    }

    session_ = mc_session_new(interface_.c_str(), profile_.c_str(),
                              owner_.c_str(), static_cast<uint64_t>(watchdog_ms_));
    if (session_ == nullptr) {
      RCLCPP_ERROR(get_logger(), "unable to create driver: %s", mc_last_error());
      return LifecycleCallbackReturn::FAILURE;
    }

    state_publisher_ =
        create_publisher<sensor_msgs::msg::JointState>("joint_states", 10);
    command_subscription_ =
        create_subscription<std_msgs::msg::Float64MultiArray>(
            "~/command/" + mode_name_, 10,
            [this](std_msgs::msg::Float64MultiArray::ConstSharedPtr message) {
              if (get_current_state().id() !=
                  lifecycle_msgs::msg::State::PRIMARY_STATE_ACTIVE) {
                return;
              }
              if (message->data.size() != 3) {
                RCLCPP_WARN_THROTTLE(get_logger(), *get_clock(), 1000,
                                     "command must contain three values");
                return;
              }
              const int result = mc_session_submit(
                  session_, mode_, message->data[0], message->data[1],
                  message->data[2]);
              if (result != 0) {
                RCLCPP_WARN_THROTTLE(get_logger(), *get_clock(), 1000,
                                     "command rejected: %s", mc_last_error());
              }
            });

    home_service_ = create_service<std_srvs::srv::Trigger>(
        "~/home", [this](const std::shared_ptr<std_srvs::srv::Trigger::Request>,
                         std::shared_ptr<std_srvs::srv::Trigger::Response> response) {
          operation(response, mc_session_home, "home");
        });
    idle_service_ = create_service<std_srvs::srv::Trigger>(
        "~/idle", [this](const std::shared_ptr<std_srvs::srv::Trigger::Request>,
                         std::shared_ptr<std_srvs::srv::Trigger::Response> response) {
          operation(response, mc_session_idle, "idle");
        });
    reset_service_ = create_service<std_srvs::srv::Trigger>(
        "~/reset_estop",
        [this](const std::shared_ptr<std_srvs::srv::Trigger::Request>,
               std::shared_ptr<std_srvs::srv::Trigger::Response> response) {
          operation(response, mc_session_reset_estop, "reset estop");
        });

    RCLCPP_INFO(get_logger(), "configured mode=%s interface=%s watchdog=%ldms",
                mode_name_.c_str(), interface_.c_str(),
                static_cast<long>(watchdog_ms_));
    return LifecycleCallbackReturn::SUCCESS;
  }

  LifecycleCallbackReturn on_activate(
      const rclcpp_lifecycle::State &) override {
    if (session_ == nullptr) {
      return LifecycleCallbackReturn::FAILURE;
    }
    if (mc_session_start(session_) != 0) {
      RCLCPP_ERROR(get_logger(), "activation refused: %s", mc_last_error());
      return LifecycleCallbackReturn::FAILURE;
    }
    watchdog_reported_ = false;
    state_publisher_->on_activate();
    state_timer_ = create_wall_timer(
        std::chrono::milliseconds(20), [this]() { publish_state(); });
    RCLCPP_INFO(get_logger(), "driver active; command topic ~/command/%s",
                mode_name_.c_str());
    return LifecycleCallbackReturn::SUCCESS;
  }

  LifecycleCallbackReturn on_deactivate(
      const rclcpp_lifecycle::State &) override {
    if (state_timer_) {
      state_timer_->cancel();
      state_timer_.reset();
    }
    if (session_ != nullptr && mc_session_stop(session_) != 0) {
      RCLCPP_ERROR(get_logger(), "stop was not clean: %s", mc_last_error());
      return LifecycleCallbackReturn::FAILURE;
    }
    if (state_publisher_) {
      state_publisher_->on_deactivate();
    }
    RCLCPP_INFO(get_logger(), "driver inactive; ownership lease released");
    return LifecycleCallbackReturn::SUCCESS;
  }

  LifecycleCallbackReturn on_cleanup(
      const rclcpp_lifecycle::State &) override {
    command_subscription_.reset();
    home_service_.reset();
    idle_service_.reset();
    reset_service_.reset();
    state_publisher_.reset();
    if (session_ != nullptr) {
      mc_session_stop(session_);
      mc_session_destroy(session_);
      session_ = nullptr;
    }
    return LifecycleCallbackReturn::SUCCESS;
  }

  LifecycleCallbackReturn on_shutdown(
      const rclcpp_lifecycle::State &) override {
    if (session_ != nullptr) {
      mc_session_stop(session_);
    }
    return LifecycleCallbackReturn::SUCCESS;
  }

 private:
  using Operation = int (*)(Session *);

  void operation(const std::shared_ptr<std_srvs::srv::Trigger::Response> &response,
                 Operation call, const char *name) {
    if (session_ == nullptr ||
        get_current_state().id() != lifecycle_msgs::msg::State::PRIMARY_STATE_ACTIVE) {
      response->success = false;
      response->message = "driver is not active";
      return;
    }
    const int result = call(session_);
    response->success = result == 0;
    response->message = result == 0 ? std::string(name) + " queued"
                                    : std::string(mc_last_error());
  }

  void publish_state() {
    McSnapshot snapshot{};
    if (session_ == nullptr ||
        mc_session_snapshot(session_, &snapshot) != 0 ||
        snapshot.running == 0 || snapshot.feedback_valid == 0) {
      return;
    }
    const bool watchdog = snapshot.watchdog_latched != 0;
    if (watchdog != watchdog_reported_) {
      watchdog_reported_ = watchdog;
      if (watchdog) {
        RCLCPP_ERROR(get_logger(),
                     "cyclic command watchdog tripped; motors commanded idle; "
                     "call ~/idle before streaming commands again");
      } else {
        RCLCPP_INFO(get_logger(), "cyclic command watchdog rearmed");
      }
    }
    sensor_msgs::msg::JointState state;
    state.header.stamp = now();
    state.name = joint_names_;
    state.position.assign(snapshot.position, snapshot.position + 3);
    state.velocity.assign(snapshot.velocity, snapshot.velocity + 3);
    state.effort.assign(snapshot.effort, snapshot.effort + 3);
    state_publisher_->publish(state);
  }

  Session *session_ = nullptr;
  std::string interface_;
  std::string profile_;
  std::string mode_name_;
  std::string owner_;
  int64_t watchdog_ms_ = 500;
  int mode_ = 0;
  bool watchdog_reported_ = false;
  std::vector<std::string> joint_names_;
  rclcpp_lifecycle::LifecyclePublisher<sensor_msgs::msg::JointState>::SharedPtr
      state_publisher_;
  rclcpp::Subscription<std_msgs::msg::Float64MultiArray>::SharedPtr
      command_subscription_;
  rclcpp::Service<std_srvs::srv::Trigger>::SharedPtr home_service_;
  rclcpp::Service<std_srvs::srv::Trigger>::SharedPtr idle_service_;
  rclcpp::Service<std_srvs::srv::Trigger>::SharedPtr reset_service_;
  rclcpp::TimerBase::SharedPtr state_timer_;
};

int main(int argc, char **argv) {
  rclcpp::init(argc, argv);
  auto node = std::make_shared<GantryNode>(rclcpp::NodeOptions());
  rclcpp::executors::SingleThreadedExecutor executor;
  executor.add_node(node->get_node_base_interface());
  executor.spin();
  rclcpp::shutdown();
  return 0;
}
