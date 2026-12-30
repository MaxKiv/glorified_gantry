use uom::si::{f64::Length, length::millimeter};

#[derive(Debug, Clone, PartialEq)]
pub struct GantrySkew {
    pub x: Option<Length>,
    pub y: Option<Length>,
    pub z: Option<Length>,
}

impl GantrySkew {
    pub fn exceeds(&self, val: Length) -> bool {
        self.x.is_some_and(|skew| skew > val)
            | self.y.is_some_and(|skew| skew > val)
            | self.z.is_some_and(|skew| skew > val)
    }
}

impl std::fmt::Display for GantrySkew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "skew({:?}, {:?}, {:?})",
            self.x.map(|skew| skew.get::<millimeter>()),
            self.y.map(|skew| skew.get::<millimeter>()),
            self.z.map(|skew| skew.get::<millimeter>()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skew_detects_threshold_on_all_axes() {
        let limit = Length::new::<millimeter>(1.0);
        let small = Length::new::<millimeter>(0.5);
        let large = Length::new::<millimeter>(1.5);
        assert!(
            !GantrySkew {
                x: Some(small),
                y: None,
                z: None
            }
            .exceeds(limit)
        );
        assert!(
            GantrySkew {
                x: Some(large),
                y: None,
                z: None
            }
            .exceeds(limit)
        );
        assert!(
            GantrySkew {
                x: None,
                y: Some(large),
                z: None
            }
            .exceeds(limit)
        );
        assert!(
            GantrySkew {
                x: None,
                y: None,
                z: Some(large)
            }
            .exceeds(limit)
        );
        assert!(
            !GantrySkew {
                x: None,
                y: None,
                z: None
            }
            .exceeds(limit)
        );
    }
}
