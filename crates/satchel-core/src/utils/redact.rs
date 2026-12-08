//! `Debug` for types that carry secrets.

/// Implements `Debug` for a struct with secret fields: `shown` fields print
/// normally, `secret` fields print as `[redacted]`.
///
/// Every field has to be named in one list or the other, so a field added
/// later breaks the build here instead of leaking through a derive.
#[macro_export]
macro_rules! impl_redacted_debug {
    ($name:ident $(<$lt:lifetime>)? { $($shown:ident),* $(,)? ; secret: $($secret:ident),+ $(,)? }) => {
        impl $(<$lt>)? ::std::fmt::Debug for $name $(<$lt>)? {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                let Self { $($shown,)* $($secret,)+ } = self;
                f.debug_struct(stringify!($name))
                    $(.field(stringify!($shown), $shown))*
                    $(.field(stringify!($secret), &{ let _ = $secret; "[redacted]" }))+
                    .finish()
            }
        }
    };
}

#[cfg(test)]
mod tests {
    #[allow(dead_code)]
    struct Login<'a> {
        user: String,
        password: String,
        hint: Option<&'a str>,
    }
    crate::impl_redacted_debug!(Login<'a> { user, hint; secret: password });

    #[test]
    fn secrets_never_reach_the_debug_output() {
        let login = Login {
            user: "alice".into(),
            password: "hunter2".into(),
            hint: Some("pet"),
        };
        let printed = format!("{login:?} {login:#?}");
        assert!(!printed.contains("hunter2"));
        assert!(printed.contains("alice") && printed.contains("[redacted]"));
    }
}
