#ifndef GANTRY_ROS2_CYCLIC_DRIVER_H
#define GANTRY_ROS2_CYCLIC_DRIVER_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct Session Session;

typedef struct {
  uint64_t cycle;
  double position[3];
  double velocity[3];
  double effort[3];
  uint8_t feedback_valid;
  uint8_t estop_latched;
  uint8_t watchdog_latched;
  uint8_t rt_state;
  uint8_t running;
  uint64_t timeout_ms;
} McSnapshot;

Session *mc_session_new(const char *interface, const char *profile,
                        const char *owner, uint64_t watchdog_ms);
int mc_session_start(Session *session);
int mc_session_stop(Session *session);
int mc_session_submit(Session *session, int mode, double x, double y, double z);
int mc_session_home(Session *session);
int mc_session_idle(Session *session);
int mc_session_reset_estop(Session *session);
int mc_session_snapshot(Session *session, McSnapshot *output);
void mc_session_destroy(Session *session);
const char *mc_last_error(void);

#ifdef __cplusplus
}
#endif

#endif
