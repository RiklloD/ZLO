//! [`test_double!`](crate::test_double): stand-ins for wide port traits.

/// Runs a port's own default methods on a double that did not override them.
#[doc(hidden)]
pub struct PortDefaults<'a, T: ?Sized>(pub &'a T);

/// Runs a port's `derived` default methods on top of the double's own methods.
#[doc(hidden)]
pub struct PortDerived<'a, T: ?Sized>(pub &'a T);

/// Declares `$double`, a companion to the port trait `$port` for hand-written
/// test doubles: implement `$double`, override only the methods the test cares
/// about, and the type implements `$port`. Every other call goes to `inner()`
/// when the double names one. Without it, a method listed under `defaults`
/// keeps the port's own default body and any other call panics. A method listed
/// under `derived` always keeps the port's default body, which is built from the
/// other methods, so it sees what the double overrides.
///
/// Invoke it beside the port, gated on `any(test, feature = "test-support")`.
#[macro_export]
macro_rules! test_double {
    ($(#[$meta:meta])* $double:ident for $port:ident {
        $(fn $sync:ident(&self $(, $sync_arg:ident: $sync_ty:ty)*) $(-> $sync_ret:ty)?;)*
        $(async fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?;)*
        defaults {
            $(fn $dsync:ident(&self $(, $dsync_arg:ident: $dsync_ty:ty)*) $(-> $dsync_ret:ty)?;)*
            $(async fn $dname:ident(&self $(, $darg:ident: $dty:ty)*) $(-> $dret:ty)?;)*
        }
        $(derived {
            $(async fn $vname:ident(&self $(, $varg:ident: $vty:ty)*) $(-> $vret:ty)?;)*
        })?
    }) => {
        $(#[$meta])*
        #[$crate::__async_trait]
        pub trait $double: Send + Sync {
            fn inner(&self) -> Option<&dyn $port> {
                None
            }
            $(fn $sync(&self $(, $sync_arg: $sync_ty)*) $(-> $sync_ret)? {
                match self.inner() {
                    Some(inner) => inner.$sync($($sync_arg),*),
                    None => panic!(concat!("unexpected ", stringify!($sync), " call")),
                }
            })*
            $(async fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                match self.inner() {
                    Some(inner) => inner.$name($($arg),*).await,
                    None => panic!(concat!("unexpected ", stringify!($name), " call")),
                }
            })*
            $(fn $dsync(&self $(, $dsync_arg: $dsync_ty)*) $(-> $dsync_ret)? {
                match self.inner() {
                    Some(inner) => inner.$dsync($($dsync_arg),*),
                    None => $port::$dsync(&$crate::PortDefaults(self) $(, $dsync_arg)*),
                }
            })*
            $(async fn $dname(&self $(, $darg: $dty)*) $(-> $dret)? {
                match self.inner() {
                    Some(inner) => inner.$dname($($darg),*).await,
                    None => $port::$dname(&$crate::PortDefaults(self) $(, $darg)*).await,
                }
            })*
            $($(async fn $vname(&self $(, $varg: $vty)*) $(-> $vret)? {
                $port::$vname(&$crate::PortDerived(self) $(, $varg)*).await
            })*)?
        }

        #[$crate::__async_trait]
        impl<T: $double> $port for T {
            $(fn $sync(&self $(, $sync_arg: $sync_ty)*) $(-> $sync_ret)? {
                $double::$sync(self $(, $sync_arg)*)
            })*
            $(async fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                $double::$name(self $(, $arg)*).await
            })*
            $(fn $dsync(&self $(, $dsync_arg: $dsync_ty)*) $(-> $dsync_ret)? {
                $double::$dsync(self $(, $dsync_arg)*)
            })*
            $(async fn $dname(&self $(, $darg: $dty)*) $(-> $dret)? {
                $double::$dname(self $(, $darg)*).await
            })*
            $($(async fn $vname(&self $(, $varg: $vty)*) $(-> $vret)? {
                $double::$vname(self $(, $varg)*).await
            })*)?
        }

        #[$crate::__async_trait]
        impl<T: $double + ?Sized> $port for $crate::PortDefaults<'_, T> {
            $(fn $sync(&self $(, $sync_arg: $sync_ty)*) $(-> $sync_ret)? {
                $double::$sync(self.0 $(, $sync_arg)*)
            })*
            $(async fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                $double::$name(self.0 $(, $arg)*).await
            })*
        }

        #[$crate::__async_trait]
        impl<T: $double + ?Sized> $port for $crate::PortDerived<'_, T> {
            $(fn $sync(&self $(, $sync_arg: $sync_ty)*) $(-> $sync_ret)? {
                $double::$sync(self.0 $(, $sync_arg)*)
            })*
            $(async fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                $double::$name(self.0 $(, $arg)*).await
            })*
            $(fn $dsync(&self $(, $dsync_arg: $dsync_ty)*) $(-> $dsync_ret)? {
                $double::$dsync(self.0 $(, $dsync_arg)*)
            })*
            $(async fn $dname(&self $(, $darg: $dty)*) $(-> $dret)? {
                $double::$dname(self.0 $(, $darg)*).await
            })*
        }
    };
}
