#pragma once
#include <math.h>

// x measures the center, y measures the top, both in AppKit coordinates.
// Store these anchors independently of the animation's changing width/height.
static inline double bua_clamp(double v, double low, double high) {
    return fmax(low, fmin(v, high));
}

static inline double bua_snap(double v, double low, double high) {
    if (v < low + 12) return low;
    if (v > high - 12) return high;
    return v;
}

static inline double bua_panel_x(double center, double width, double left, double right) {
    return bua_clamp(center - width * 0.5, left, right - width);
}

static inline double bua_panel_y(double top, double height, double bottom, double upper) {
    return bua_clamp(top - height, bottom, upper - height);
}
