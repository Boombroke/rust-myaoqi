//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) local user data protection.

use std::io;

/// Encrypts `plaintext` for the current Windows user account using DPAPI with
/// `CRYPTPROTECT_UI_FORBIDDEN`. Optional additional `entropy` binds the
/// ciphertext so decryption requires the exact same entropy bytes.
pub fn dpapi_encrypt(plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use crate::ffi::{
            last_error, CryptProtectData, LocalFree, CRYPTPROTECT_UI_FORBIDDEN, DATA_BLOB,
        };

        let in_len = u32::try_from(plaintext.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "plaintext exceeds u32::MAX")
        })?;
        let entropy_len = u32::try_from(entropy.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "entropy exceeds u32::MAX")
        })?;

        // CryptProtectData rejects a null pbData even when cbData == 0, so
        // provide a valid non-null stack address for empty plaintext slices.
        let mut empty_sentinel: u8 = 0;
        let data_in = DATA_BLOB {
            cbData: in_len,
            pbData: if plaintext.is_empty() {
                &mut empty_sentinel as *mut u8
            } else {
                plaintext.as_ptr() as *mut u8
            },
        };

        let entropy_blob = DATA_BLOB {
            cbData: entropy_len,
            pbData: if entropy.is_empty() {
                ptr::null_mut()
            } else {
                entropy.as_ptr() as *mut u8
            },
        };
        let entropy_ptr = if entropy.is_empty() {
            ptr::null()
        } else {
            &entropy_blob as *const DATA_BLOB
        };

        let mut data_out = DATA_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        let ok = unsafe {
            CryptProtectData(
                &data_in,
                ptr::null(),
                entropy_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }

        let result = if data_out.cbData == 0 || data_out.pbData.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize) }
                .to_vec()
        };

        if !data_out.pbData.is_null() {
            unsafe {
                LocalFree(data_out.pbData.cast::<c_void>());
            }
        }
        Ok(result)
    }
    #[cfg(not(windows))]
    {
        let _ = (plaintext, entropy);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "DPAPI is only supported on Windows",
        ))
    }
}

/// Decrypts a DPAPI blob produced by [`dpapi_encrypt`] for the current Windows user
/// account using `CRYPTPROTECT_UI_FORBIDDEN` and the matching `entropy`.
pub fn dpapi_decrypt(ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::ptr;

        use crate::ffi::{
            last_error, CryptUnprotectData, LocalFree, CRYPTPROTECT_UI_FORBIDDEN, DATA_BLOB,
        };

        if ciphertext.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DPAPI ciphertext is empty",
            ));
        }

        let in_len = u32::try_from(ciphertext.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "ciphertext exceeds u32::MAX")
        })?;
        let entropy_len = u32::try_from(entropy.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "entropy exceeds u32::MAX")
        })?;

        let data_in = DATA_BLOB {
            cbData: in_len,
            pbData: ciphertext.as_ptr() as *mut u8,
        };

        let entropy_blob = DATA_BLOB {
            cbData: entropy_len,
            pbData: if entropy.is_empty() {
                ptr::null_mut()
            } else {
                entropy.as_ptr() as *mut u8
            },
        };
        let entropy_ptr = if entropy.is_empty() {
            ptr::null()
        } else {
            &entropy_blob as *const DATA_BLOB
        };

        let mut data_out = DATA_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                ptr::null_mut(),
                entropy_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }

        let result = if data_out.cbData == 0 || data_out.pbData.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize) }
                .to_vec()
        };

        if !data_out.pbData.is_null() {
            unsafe {
                // Scrub decrypted plaintext in the OS-allocated buffer before freeing.
                for i in 0..(data_out.cbData as usize) {
                    ptr::write_volatile(data_out.pbData.add(i), 0);
                }
                LocalFree(data_out.pbData.cast::<c_void>());
            }
        }
        Ok(result)
    }
    #[cfg(not(windows))]
    {
        let _ = (ciphertext, entropy);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "DPAPI is only supported on Windows",
        ))
    }
}
