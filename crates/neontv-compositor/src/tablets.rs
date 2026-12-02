//! Drawing tablets (tablet-v2): libinput tablets and their tools are
//! announced to clients, which get proximity, motion, pressure, tilt,
//! tip and button events. Tablets map onto the primary screen; the pen
//! also moves the shell's pointer, and its tip clicks on the grid.
//!
//! `compositor.tablet` drives a virtual tablet for automation and tests.

use crate::state::Neon;
use neontv_grid::View;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend, ProximityState,
    TabletToolButtonEvent, TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent, TabletToolProximityEvent,
    TabletToolTipEvent, TabletToolTipState, TabletToolType,
};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::tablet_manager::{TabletDescriptor, TabletSeatTrait};

smithay::delegate_tablet_manager!(Neon);

/// Left mouse button (evdev `BTN_LEFT`).
const BTN_LEFT: u32 = 0x110;

/// The virtual tablet's state.
#[derive(Debug, Default)]
pub struct Virtual {
    added: bool,
    near: bool,
    down: bool,
}

fn virtual_tablet() -> TabletDescriptor {
    TabletDescriptor { name: "NeonTV virtual tablet".into(), usb_id: None, syspath: None }
}

fn virtual_pen() -> TabletToolDescriptor {
    TabletToolDescriptor {
        tool_type: TabletToolType::Pen,
        hardware_serial: 1,
        hardware_id_wacom: 0,
        capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
    }
}

impl Neon {
    /// A device appeared or went away.
    pub fn tablet_device<D: Device>(&mut self, device: &D, added: bool) {
        if !device.has_capability(DeviceCapability::TabletTool) {
            return;
        }
        let seat = self.seat.tablet_seat();
        let desc = TabletDescriptor::from(device);
        if added {
            tracing::info!("tablet {}", desc.name);
            seat.add_tablet::<Neon>(&self.display_handle, &desc);
        } else {
            seat.remove_tablet(&desc);
        }
    }

    /// The pen moves the shell pointer too (without telling the pointer's
    /// focus about it twice: clients get tablet events instead).
    fn pen_pointer(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.keys.last_input = crate::keys::InputKind::Couch;
        self.pointer_motion_to(pos, time);
    }

    /// Whether a tip press lands on the shell (grid, buttons) rather than a
    /// client.
    fn pen_on_shell(&self) -> bool {
        matches!(self.grid.view(), View::Grid) || self.surface_under(self.pointer_location).is_none()
    }

    pub fn tablet_proximity<B: InputBackend>(&mut self, evt: &B::TabletToolProximityEvent) {
        let size = self.output_size();
        let pos = evt.position_transformed(size);
        let seat = self.seat.tablet_seat();
        let dh = self.display_handle.clone();
        let tool = seat.add_tool::<Neon>(self, &dh, &evt.tool());
        let tablet = seat.get_tablet(&TabletDescriptor::from(&evt.device()));
        self.pen_pointer(pos, evt.time_msec());
        let under = self.surface_under(pos);
        if let (Some(tablet), Some(under)) = (tablet, under) {
            match evt.state() {
                ProximityState::In => {
                    tool.proximity_in(pos, under, &tablet, SERIAL_COUNTER.next_serial(), evt.time_msec())
                }
                ProximityState::Out => tool.proximity_out(evt.time_msec()),
            }
        } else if evt.state() == ProximityState::Out {
            tool.proximity_out(evt.time_msec());
        }
    }

    pub fn tablet_axis<B: InputBackend>(&mut self, evt: &B::TabletToolAxisEvent) {
        let size = self.output_size();
        let pos = evt.position_transformed(size);
        self.pen_pointer(pos, evt.time_msec());
        let seat = self.seat.tablet_seat();
        let (Some(tablet), Some(tool)) =
            (seat.get_tablet(&TabletDescriptor::from(&evt.device())), seat.get_tool(&evt.tool()))
        else {
            return;
        };
        if evt.pressure_has_changed() {
            tool.pressure(evt.pressure());
        }
        if evt.distance_has_changed() {
            tool.distance(evt.distance());
        }
        if evt.tilt_has_changed() {
            tool.tilt(evt.tilt());
        }
        if evt.slider_has_changed() {
            tool.slider_position(evt.slider_position());
        }
        if evt.rotation_has_changed() {
            tool.rotation(evt.rotation());
        }
        if evt.wheel_has_changed() {
            tool.wheel(evt.wheel_delta(), evt.wheel_delta_discrete());
        }
        let under = self.surface_under(pos);
        tool.motion(pos, under, &tablet, SERIAL_COUNTER.next_serial(), evt.time_msec());
    }

    pub fn tablet_tip<B: InputBackend>(&mut self, evt: &B::TabletToolTipEvent) {
        let down = evt.tip_state() == TabletToolTipState::Down;
        self.pen_tip(&evt.tool(), down, evt.time_msec());
    }

    fn pen_tip(&mut self, desc: &TabletToolDescriptor, down: bool, time: u32) {
        // On the shell the tip is a left click; over a client, a tip event.
        if self.pen_on_shell() {
            let state = if down { ButtonState::Pressed } else { ButtonState::Released };
            self.pointer_button(BTN_LEFT, state, time);
            return;
        }
        let Some(tool) = self.seat.tablet_seat().get_tool(desc) else { return };
        if down {
            tool.tip_down(SERIAL_COUNTER.next_serial(), time);
            // Like a click: raise what was touched.
            if let Some((surface, _)) = self.surface_under(self.pointer_location)
                && let Some(id) = self.window_id_for_surface(&surface)
            {
                self.grid.channels.raise(id);
                self.update_focus();
            }
        } else {
            tool.tip_up(time);
        }
    }

    pub fn tablet_button<B: InputBackend>(&mut self, evt: &B::TabletToolButtonEvent) {
        if let Some(tool) = self.seat.tablet_seat().get_tool(&evt.tool()) {
            tool.button(evt.button(), evt.button_state(), SERIAL_COUNTER.next_serial(), evt.time_msec());
        }
    }

    /// `compositor.tablet`: drive the virtual tablet's pen to `pos` (shell
    /// coordinates), with `pressure`, the tip `down` or not, or `out` of
    /// proximity.
    pub fn virtual_pen(&mut self, pos: Point<f64, Logical>, pressure: f64, down: bool, out: bool) -> serde_json::Value {
        let time = self.now() as u32;
        let seat = self.seat.tablet_seat();
        let desc = virtual_tablet();
        if !self.tablets.added {
            seat.add_tablet::<Neon>(&self.display_handle, &desc);
            self.tablets.added = true;
        }
        let dh = self.display_handle.clone();
        let tool = seat.add_tool::<Neon>(self, &dh, &virtual_pen());
        let tablet = seat.get_tablet(&desc).expect("added");
        if out {
            if self.tablets.down {
                self.pen_tip(&virtual_pen(), false, time);
                self.tablets.down = false;
            }
            tool.proximity_out(time);
            self.tablets.near = false;
            return serde_json::json!({"near": false});
        }
        self.pen_pointer(pos, time);
        let pos = self.pointer_location;
        let under = self.surface_under(pos);
        if !self.tablets.near {
            if let Some(u) = under.clone() {
                tool.proximity_in(pos, u, &tablet, SERIAL_COUNTER.next_serial(), time);
            }
            self.tablets.near = true;
        }
        tool.pressure(pressure.clamp(0.0, 1.0));
        tool.motion(pos, under, &tablet, SERIAL_COUNTER.next_serial(), time);
        if down != self.tablets.down {
            self.pen_tip(&virtual_pen(), down, time);
            self.tablets.down = down;
        }
        serde_json::json!({"near": true, "down": down, "x": pos.x, "y": pos.y})
    }
}
