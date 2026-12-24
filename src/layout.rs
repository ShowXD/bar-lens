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

    pub fn contains(&self, other: &Rect) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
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

impl TaskbarGeometry {
    /// The obstacle that limits the free space. Tooltips belong to the taskbar as well but float
    /// above it, where they cannot collide with a widget.
    pub fn last_obstacle(&self) -> Option<&Rect> {
        self.obstacles
            .iter()
            .filter(|obstacle| obstacle.bottom > 0 && obstacle.top < self.height)
            .filter(|obstacle| obstacle.left < self.notification_left - ROUNDING_PIXELS)
            .max_by_key(|obstacle| obstacle.right)
    }
}

/// The free part of the taskbar left of the notification area. Widgets take their places from
/// right to left, so the first one gets its room before the others.
pub struct FreeSpace {
    left: i32,
    right: i32,
    height: i32,
    dpi: u32,
}

impl FreeSpace {
    pub fn beside_notification_area(taskbar: &TaskbarGeometry) -> Self {
        // An obstacle reaching into the notification area leaves no room, so every widget hides.
        let last_obstacle_right = taskbar.last_obstacle().map_or(0, |obstacle| obstacle.right);
        let gap = to_pixels(GAP_DIP, taskbar.dpi);
        Self {
            left: last_obstacle_right + gap,
            right: taskbar.notification_left - gap,
            height: taskbar.height,
            dpi: taskbar.dpi,
        }
    }

    /// A 16:9 area of the taskbar's height, or `None` when it does not fit.
    pub fn take_video(&mut self) -> Option<Rect> {
        let width = self.height * 16 / 9;
        self.take(width, width)
    }

    /// An area for a widget that can shrink, or `None` when it does not fit.
    pub fn take_widget(&mut self) -> Option<Rect> {
        self.take(
            to_pixels(MINIMUM_WIDTH_DIP, self.dpi),
            to_pixels(PREFERRED_WIDTH_DIP, self.dpi),
        )
    }

    fn take(&mut self, minimum_width: i32, preferred_width: i32) -> Option<Rect> {
        let available = self.right - self.left;
        if available < minimum_width {
            return None;
        }
        let area = Rect {
            left: self.right - available.min(preferred_width),
            top: 0,
            right: self.right,
            bottom: self.height,
        };
        self.right = area.left - to_pixels(GAP_DIP, self.dpi);
        Some(area)
    }
}

pub fn to_pixels(dip: i32, dpi: u32) -> i32 {
    dip * dpi as i32 / 96
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place_widget(taskbar: &TaskbarGeometry) -> Option<Rect> {
        FreeSpace::beside_notification_area(taskbar).take_widget()
    }

    /// The horizontal extent of the video and of the widget.
    fn place_both(taskbar: &TaskbarGeometry) -> [Option<(i32, i32)>; 2] {
        let mut space = FreeSpace::beside_notification_area(taskbar);
        [space.take_video(), space.take_widget()]
            .map(|area| area.map(|area| (area.left, area.right)))
    }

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
    fn a_maximized_window_does_not_contain_the_monitor() {
        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        let monitor = rect(0, 0, 1920, 1080);
        assert!(rect(0, 0, 1920, 1080).contains(&monitor));
        assert!(!rect(-8, -8, 1928, 1040).contains(&monitor));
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

    #[test]
    fn ignores_a_tooltip_above_the_taskbar() {
        let mut taskbar = taskbar(96, 1335, 1697);
        taskbar.obstacles.push(Rect {
            left: 1650,
            top: -40,
            right: 1760,
            bottom: -8,
        });
        assert!(place_widget(&taskbar).is_some());
    }

    #[test]
    fn places_the_widget_left_of_the_video() {
        let areas = place_both(&taskbar(96, 1335, 1697));
        assert_eq!(areas, [Some((1604, 1689)), Some((1396, 1596))]);
    }

    #[test]
    fn shrinks_and_hides_the_widget_before_the_video() {
        let areas = place_both(&taskbar(96, 1450, 1697));
        assert_eq!(areas, [Some((1604, 1689)), Some((1458, 1596))]);
        let areas = place_both(&taskbar(96, 1500, 1697));
        assert_eq!(areas, [Some((1604, 1689)), None]);
        assert_eq!(place_both(&taskbar(96, 1600, 1697)), [None, None]);
    }
}
