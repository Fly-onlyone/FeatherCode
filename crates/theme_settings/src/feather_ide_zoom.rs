//! The zoom of the whole window, "Zoom IDE" of the JetBrains IDEs. It multiplies the sizes of the
//! settings without writing over them.

/// The steps of the zoom, in percent.
pub const IDE_ZOOM_STEPS: [u32; 9] = [75, 80, 90, 100, 110, 125, 150, 175, 200];

/// The window as the sizes of the settings make it.
pub const DEFAULT_IDE_ZOOM: u32 = 100;

const SMALLEST_IDE_ZOOM: u32 = 75;
const LARGEST_IDE_ZOOM: u32 = 200;

/// A percentage of the settings file as far as the zoom goes.
pub fn clamp_ide_zoom(percent: u32) -> u32 {
    percent.clamp(SMALLEST_IDE_ZOOM, LARGEST_IDE_ZOOM)
}

/// The step above `percent`, which may be between two steps when it was typed into the settings.
pub fn larger_ide_zoom(percent: u32) -> u32 {
    IDE_ZOOM_STEPS
        .into_iter()
        .find(|step| *step > percent)
        .unwrap_or(LARGEST_IDE_ZOOM)
}

/// The step below `percent`.
pub fn smaller_ide_zoom(percent: u32) -> u32 {
    IDE_ZOOM_STEPS
        .into_iter()
        .rev()
        .find(|step| *step < percent)
        .unwrap_or(SMALLEST_IDE_ZOOM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ide_zoom_steps_and_their_ends() {
        let mut percent = DEFAULT_IDE_ZOOM;
        let mut steps = Vec::new();
        for _ in 0..6 {
            percent = larger_ide_zoom(percent);
            steps.push(percent);
        }
        assert_eq!(steps, [110, 125, 150, 175, 200, 200]);

        steps.clear();
        for _ in 0..9 {
            percent = smaller_ide_zoom(percent);
            steps.push(percent);
        }
        assert_eq!(steps, [175, 150, 125, 110, 100, 90, 80, 75, 75]);

        assert_eq!(larger_ide_zoom(115), 125);
        assert_eq!(smaller_ide_zoom(115), 110);
        assert_eq!(larger_ide_zoom(500), 200);
        assert_eq!(smaller_ide_zoom(10), 75);
        assert_eq!(clamp_ide_zoom(10), 75);
        assert_eq!(clamp_ide_zoom(500), 200);
    }
}
