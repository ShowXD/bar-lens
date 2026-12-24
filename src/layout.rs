const PREFERRED_WIDTH_DIP: i32 = 200;
const MINIMUM_WIDTH_DIP: i32 = 96;
const GAP_DIP: i32 = 8;
/// At fractional scales UI Automation reports the first notification button one pixel left of
/// the notification area that contains it.
const ROUNDING_PIXELS: i32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// Taskbar geometry in physical pixels, relative to the taskbar's top-left corner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskbarGeometry {
    pub height: i32,
    pub dpi: u32,
    pub notification_left: i32,
    pub obstacles: Vec<Rect>,
}

/// Places the widget left of the notification area, or returns `None` when it does not fit.
pub fn place_widget(taskbar: &TaskbarGeometry) -> Option<Rect> {
    let to_pixels = |dip: i32| dip * taskbar.dpi as i32 / 96;
    let gap = to_pixels(GAP_DIP);
    // An obstacle reaching into the notification area leaves no room, so the widget hides.
    let last_obstacle_right = taskbar
        .obstacles
        .iter()
        .filter(|obstacle| obstacle.left < taskbar.notification_left - ROUNDING_PIXELS)
        .map(|obstacle| obstacle.right)
        .max()
        .unwrap_or(0);

    let right = taskbar.notification_left - gap;
    let available = right - (last_obstacle_right + gap);
    if available < to_pixels(MINIMUM_WIDTH_DIP) {
        return None;
    }
    Some(Rect {
        left: right - available.min(to_pixels(PREFERRED_WIDTH_DIP)),
        top: 0,
        right,
        bottom: taskbar.height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taskbar(dpi: u32, last_button_right: i32, notification_left: i32) -> TaskbarGeometry {
        let button = |left, right| Rect {
            left,
            top: 0,
            right,
            bottom: 48,
        };
        TaskbarGeometry {
            height: 48,
            dpi,
            notification_left,
            obstacles: vec![
                button(600, last_button_right),
                button(notification_left, notification_left + 32),
            ],
        }
    }

    #[test]
    fn uses_preferred_width_next_to_notification_area() {
        let rect = place_widget(&taskbar(96, 1335, 1697)).unwrap();
        assert_eq!((rect.left, rect.right), (1489, 1689));
        assert_eq!(rect.height(), 48);
    }

    #[test]
    fn scales_with_dpi() {
        let rect = place_widget(&taskbar(144, 1000, 1697)).unwrap();
        assert_eq!((rect.width(), rect.right), (300, 1685));
    }

    #[test]
    fn shrinks_without_touching_the_last_button() {
        let rect = place_widget(&taskbar(96, 1550, 1697)).unwrap();
        assert_eq!((rect.left, rect.right), (1558, 1689));
    }

    #[test]
    fn hides_below_minimum_width() {
        assert!(place_widget(&taskbar(96, 1585, 1697)).is_some());
        assert_eq!(place_widget(&taskbar(96, 1586, 1697)), None);
    }

    #[test]
    fn ignores_a_notification_button_rounded_to_the_left() {
        let mut taskbar = taskbar(144, 1090, 1587);
        taskbar.obstacles[1].left = 1586;
        let rect = place_widget(&taskbar).unwrap();
        assert_eq!((rect.left, rect.right), (1275, 1575));
    }

    #[test]
    fn hides_when_an_obstacle_reaches_the_notification_area() {
        assert_eq!(place_widget(&taskbar(96, 1700, 1697)), None);
    }
}
