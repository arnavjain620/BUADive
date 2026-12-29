#include "../src/notch/placement.h"
#include <assert.h>
int main(void) {
    assert(bua_panel_x(-500, 300, -1200, 0) == -650);
    assert(bua_panel_x(-1200, 492, -1200, 0) == -1200);
    assert(bua_panel_x(0, 166, -1200, 0) == -166);
    assert(bua_panel_x(0, 492, -1200, 0) == -492);
    assert(bua_panel_y(25, 26, 25, 900) == 25);
    assert(bua_panel_y(25, 220, 25, 900) == 25);
    assert(bua_panel_y(1080, 220, 25, 900) == 680);
    assert(bua_snap(101, 95, 890) == 95);
    assert(bua_snap(885, 95, 890) == 890);
    assert(bua_snap(510, 95, 890) == 510);
    assert(bua_clamp(0, 0, -30) == 0);
    return 0;
}
