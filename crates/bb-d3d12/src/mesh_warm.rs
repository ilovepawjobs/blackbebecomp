use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Shaders {
    pub gs: u64,
    pub ps: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Variant {
    pub topology: u32,
    pub dsv: u32,
    pub rtvs: Vec<u32>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Recipe {
    pub shaders: Shaders,
    pub variant: Option<Variant>,
}

impl FromStr for Recipe {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, ()> {
        fn hash(x: &str) -> Result<u64, ()> {
            if x.len() != 16 || !x.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(());
            }
            u64::from_str_radix(x, 16).map_err(|_| ())
        }

        let mut fields = s.trim().split('/');
        let stages = fields.next().ok_or(())?;
        let (gs, ps) = stages.split_once(':').map_or((stages, None), |(g, p)| (g, Some(p)));
        let shaders = Shaders { gs: hash(gs)?, ps: ps.map(hash).transpose()? };
        let number = |x: &str| x.parse::<u16>().map(u32::from).map_err(|_| ());
        let variant = match fields.next() {
            None => None,
            Some(topology) => {
                let dsv = number(fields.next().ok_or(())?)?;
                let rtvs = match fields.next().ok_or(())? {
                    "-" => Vec::new(),
                    formats => formats.split(',').map(number).collect::<Result<Vec<_>, _>>()?,
                };
                if fields.next().is_some() || rtvs.len() > 8 {
                    return Err(());
                }
                Some(Variant { topology: number(topology)?, dsv, rtvs })
            }
        };
        Ok(Self { shaders, variant })
    }
}

impl fmt::Display for Recipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.shaders.gs)?;
        if let Some(ps) = self.shaders.ps {
            write!(f, ":{ps:016x}")?;
        }
        if let Some(v) = &self.variant {
            write!(f, "/{}/{}/", v.topology, v.dsv)?;
            if v.rtvs.is_empty() {
                f.write_str("-")?;
            }
            for (i, format) in v.rtvs.iter().enumerate() {
                if i != 0 {
                    f.write_str(",")?;
                }
                write!(f, "{format}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_keep_depth_only_and_ordered_render_targets_distinct() {
        for input in [
            "379ff16325dbf4d2",
            "379ff16325dbf4d2/0/40/-",
            "81d3d7235232c6de:40b75959dddb6f36/0/40/28,0,10",
        ] {
            let recipe: Recipe = input.parse().unwrap();
            assert_eq!(recipe.to_string(), input);
        }
        let mixed: Recipe = "81d3d7235232c6de:40b75959dddb6f36/0/40/28,0,10".parse().unwrap();
        assert_eq!(mixed.variant.unwrap().rtvs, vec![28, 0, 10]);
    }

    #[test]
    fn incomplete_or_invalid_recipes_are_rejected() {
        for input in [
            "", "+379ff16325dbf4d", "379ff16325dbf4d2:",
            "379ff16325dbf4d2/0/40", "379ff16325dbf4d2/0/40/",
            "379ff16325dbf4d2/0/40/1,2,3,4,5,6,7,8,9",
            "379ff16325dbf4d2/0/65536/-", "379ff16325dbf4d2/0/40/-/0",
        ] {
            assert!(input.parse::<Recipe>().is_err(), "{input}");
        }
    }
}
