@file:Suppress("NAME_SHADOWING")

package com.zeex.core.uniffi.contracts

import com.sun.jna.Library
import com.sun.jna.IntegerType
import com.sun.jna.Native
import com.sun.jna.Pointer
import com.sun.jna.Structure
import com.sun.jna.Callback
import com.sun.jna.ptr.*
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.CharBuffer
import java.nio.charset.CodingErrorAction
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.ConcurrentHashMap

@Structure.FieldOrder("capacity", "len", "data")
open class RustBuffer : Structure() {

    @JvmField var capacity: Long = 0
    @JvmField var len: Long = 0
    @JvmField var data: Pointer? = null

    class ByValue: RustBuffer(), Structure.ByValue
    class ByReference: RustBuffer(), Structure.ByReference

   internal fun setValue(other: RustBuffer) {
        capacity = other.capacity
        len = other.len
        data = other.data
    }

    companion object {
        internal fun alloc(size: ULong = 0UL) = uniffiRustCall() { status ->

            UniffiLib.ffi_zeex_core_rustbuffer_alloc(size.toLong(), status)
        }.also {
            if(it.data == null) {
               throw RuntimeException("RustBuffer.alloc() returned null data pointer (size=${size})")
           }
        }

        internal fun create(capacity: ULong, len: ULong, data: Pointer?): RustBuffer.ByValue {
            var buf = RustBuffer.ByValue()
            buf.capacity = capacity.toLong()
            buf.len = len.toLong()
            buf.data = data
            return buf
        }

        internal fun free(buf: RustBuffer.ByValue) = uniffiRustCall() { status ->
            UniffiLib.ffi_zeex_core_rustbuffer_free(buf, status)
        }
    }

    @Suppress("TooGenericExceptionThrown")
    fun asByteBuffer() =
        this.data?.getByteBuffer(0, this.len)?.also {
            it.order(ByteOrder.BIG_ENDIAN)
        }
}

@Structure.FieldOrder("len", "data")
internal open class ForeignBytes : Structure() {
    @JvmField var len: Int = 0
    @JvmField var data: Pointer? = null

    class ByValue : ForeignBytes(), Structure.ByValue
}

internal object FfiConverterByRefBytes : FfiConverter<java.nio.ByteBuffer, ForeignBytes.ByValue> {
    override fun lower(value: java.nio.ByteBuffer): ForeignBytes.ByValue {
        require(value.isDirect) { "UniFFI zero-copy &[u8] requires a direct ByteBuffer. Use ByteBuffer.allocateDirect()." }
        val remaining = value.remaining()
        val fb = ForeignBytes.ByValue()
        fb.len = remaining

        fb.data = if (remaining == 0) null else com.sun.jna.Native.getDirectBufferPointer(value)?.share(value.position().toLong())
        return fb
    }

    override fun lift(value: ForeignBytes.ByValue): java.nio.ByteBuffer =
        error("ByRef bytes cannot be lifted: zero-copy &[u8] only flows foreign->Rust")

    override fun read(buf: java.nio.ByteBuffer): java.nio.ByteBuffer =
        error("ByRef bytes cannot be read from a buffer: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")

    override fun write(value: java.nio.ByteBuffer, buf: java.nio.ByteBuffer): Unit =
        error("ByRef bytes cannot be written to a buffer: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")

    override fun allocationSize(value: java.nio.ByteBuffer): ULong =
        error("ByRef bytes have no RustBuffer allocation size: zero-copy &[u8] is only supported in argument position, not nested in records/options/etc.")
}

public interface FfiConverter<KotlinType, FfiType> {

    fun lift(value: FfiType): KotlinType

    fun lower(value: KotlinType): FfiType

    fun read(buf: ByteBuffer): KotlinType

    fun allocationSize(value: KotlinType): ULong

    fun write(value: KotlinType, buf: ByteBuffer)

    fun lowerIntoRustBuffer(value: KotlinType): RustBuffer.ByValue {
        val rbuf = RustBuffer.alloc(allocationSize(value))
        try {
            val bbuf = checkNotNull(rbuf.data).getByteBuffer(0, rbuf.capacity).also {
                it.order(ByteOrder.BIG_ENDIAN)
            }
            write(value, bbuf)
            rbuf.writeField("len", bbuf.position().toLong())
            return rbuf
        } catch (e: Throwable) {
            RustBuffer.free(rbuf)
            throw e
        }
    }

    fun liftFromRustBuffer(rbuf: RustBuffer.ByValue): KotlinType {
        val byteBuf = checkNotNull(rbuf.asByteBuffer())
        try {
           val item = read(byteBuf)
           if (byteBuf.hasRemaining()) {
               throw RuntimeException("junk remaining in buffer after lifting, something is very wrong!!")
           }
           return item
        } finally {
            RustBuffer.free(rbuf)
        }
    }
}

public interface FfiConverterRustBuffer<KotlinType>: FfiConverter<KotlinType, RustBuffer.ByValue> {
    override fun lift(value: RustBuffer.ByValue) = liftFromRustBuffer(value)
    override fun lower(value: KotlinType) = lowerIntoRustBuffer(value)
}

internal const val UNIFFI_CALL_SUCCESS = 0.toByte()
internal const val UNIFFI_CALL_ERROR = 1.toByte()
internal const val UNIFFI_CALL_UNEXPECTED_ERROR = 2.toByte()

@Structure.FieldOrder("code", "error_buf")
internal open class UniffiRustCallStatus : Structure() {
    @JvmField var code: Byte = 0
    @JvmField var error_buf: RustBuffer.ByValue = RustBuffer.ByValue()

    class ByValue: UniffiRustCallStatus(), Structure.ByValue

    fun isSuccess(): Boolean {
        return code == UNIFFI_CALL_SUCCESS
    }

    fun isError(): Boolean {
        return code == UNIFFI_CALL_ERROR
    }

    fun isPanic(): Boolean {
        return code == UNIFFI_CALL_UNEXPECTED_ERROR
    }

    companion object {
        fun create(code: Byte, errorBuf: RustBuffer.ByValue): UniffiRustCallStatus.ByValue {
            val callStatus = UniffiRustCallStatus.ByValue()
            callStatus.code = code
            callStatus.error_buf = errorBuf
            return callStatus
        }
    }
}

class InternalException(message: String) : kotlin.Exception(message)

interface UniffiRustCallStatusErrorHandler<E> {
    fun lift(error_buf: RustBuffer.ByValue): E;
}

internal object UniffiRustCallStatusBuffer {
    private val size: Int = UniffiRustCallStatus().size()

    private val buffer = object : ThreadLocal<com.sun.jna.Memory>() {
        override fun initialValue() = com.sun.jna.Memory(size.toLong()).also { it.clear() }
    }

    fun get(): Pointer = checkNotNull(buffer.get())

    fun takeFailure(buffer: Pointer): UniffiRustCallStatus {
        val status = UniffiRustCallStatus()
        status.pointer.write(0, buffer.getByteArray(0, size), 0, size)
        status.read()
        buffer.setByte(0, UNIFFI_CALL_SUCCESS)
        return status
    }
}

private inline fun <U, E: kotlin.Exception> uniffiRustCallWithError(errorHandler: UniffiRustCallStatusErrorHandler<E>, callback: (Pointer) -> U): U {
    val status = UniffiRustCallStatusBuffer.get()
    val return_value = callback(status)

    if (status.getByte(0) != UNIFFI_CALL_SUCCESS) {
        uniffiHandleCallError(errorHandler, UniffiRustCallStatusBuffer.takeFailure(status))
    }
    return return_value
}

private fun<E: kotlin.Exception> uniffiHandleCallError(errorHandler: UniffiRustCallStatusErrorHandler<E>, status: UniffiRustCallStatus): Nothing {
    if (status.isError()) {
        throw errorHandler.lift(status.error_buf)
    } else if (status.isPanic()) {

        if (status.error_buf.len > 0) {
            throw InternalException(FfiConverterString.lift(status.error_buf))
        } else {
            throw InternalException("Rust panic")
        }
    } else {
        throw InternalException("Unknown rust call status: ${status.code}")
    }
}

object UniffiNullRustCallStatusErrorHandler: UniffiRustCallStatusErrorHandler<InternalException> {
    override fun lift(error_buf: RustBuffer.ByValue): InternalException {
        RustBuffer.free(error_buf)
        return InternalException("Unexpected CALL_ERROR")
    }
}

private inline fun <U> uniffiRustCall(callback: (Pointer) -> U): U {
    return uniffiRustCallWithError(UniffiNullRustCallStatusErrorHandler, callback)
}

internal inline fun<T> uniffiTraitInterfaceCall(
    callStatus: UniffiRustCallStatus,
    makeCall: () -> T,
    writeReturn: (T) -> Unit,
) {
    try {
        writeReturn(makeCall())
    } catch(e: kotlin.Throwable) {
        val err = try { e.stackTraceToString() } catch(_: Throwable) { "" }
        callStatus.code = UNIFFI_CALL_UNEXPECTED_ERROR
        callStatus.error_buf = FfiConverterString.lower(err)
    }
}

internal inline fun<T, reified E: Throwable> uniffiTraitInterfaceCallWithError(
    callStatus: UniffiRustCallStatus,
    makeCall: () -> T,
    writeReturn: (T) -> Unit,
    lowerError: (E) -> RustBuffer.ByValue
) {
    try {
        writeReturn(makeCall())
    } catch(e: kotlin.Throwable) {
        if (e is E) {
            callStatus.code = UNIFFI_CALL_ERROR
            callStatus.error_buf = lowerError(e)
        } else {
            val err = try { e.stackTraceToString() } catch(_: Throwable) { "" }
            callStatus.code = UNIFFI_CALL_UNEXPECTED_ERROR
            callStatus.error_buf = FfiConverterString.lower(err)
        }
    }
}

private const val UNIFFI_HANDLEMAP_INITIAL = 1.toLong()
private const val UNIFFI_HANDLEMAP_DELTA = 2.toLong()

internal class UniffiHandleMap<T: Any> {
    private val map = ConcurrentHashMap<Long, T>()

    private val counter = java.util.concurrent.atomic.AtomicLong(UNIFFI_HANDLEMAP_INITIAL)

    val size: Int
        get() = map.size

    fun insert(obj: T): Long {
        val handle = counter.getAndAdd(UNIFFI_HANDLEMAP_DELTA)
        map.put(handle, obj)
        return handle
    }

    fun clone(handle: Long): Long {
        val obj = map.get(handle) ?: throw InternalException("UniffiHandleMap.clone: Invalid handle")
        return insert(obj)
    }

    fun get(handle: Long): T {
        return map.get(handle) ?: throw InternalException("UniffiHandleMap.get: Invalid handle")
    }

    fun remove(handle: Long): T {
        return map.remove(handle) ?: throw InternalException("UniffiHandleMap: Invalid handle")
    }
}

@Synchronized
private fun findLibraryName(componentName: String): String {
    val libOverride = System.getProperty("uniffi.component.$componentName.libraryOverride")
    if (libOverride != null) {
        return libOverride
    }
    return "zeex_uniffi"
}

internal interface UniffiRustFutureContinuationCallback : com.sun.jna.Callback {
    fun callback(`data`: Long,`pollResult`: Byte,)
}
internal interface UniffiForeignFutureDroppedCallback : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
}
internal interface UniffiCallbackInterfaceFree : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
}
internal interface UniffiCallbackInterfaceClone : com.sun.jna.Callback {
    fun callback(`handle`: Long,)
    : Long
}
@Structure.FieldOrder("handle", "free")
internal open class UniffiForeignFutureDroppedCallbackStruct(
    @JvmField internal var `handle`: Long = 0.toLong(),
    @JvmField internal var `free`: UniffiForeignFutureDroppedCallback? = null,
) : Structure() {
    class UniffiByValue(
        `handle`: Long = 0.toLong(),
        `free`: UniffiForeignFutureDroppedCallback? = null,
    ): UniffiForeignFutureDroppedCallbackStruct(`handle`,`free`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureDroppedCallbackStruct) {
        `handle` = other.`handle`
        `free` = other.`free`
    }

}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU8(
    @JvmField internal var `returnValue`: Byte = 0.toByte(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Byte = 0.toByte(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU8(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU8) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU8 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU8.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI8(
    @JvmField internal var `returnValue`: Byte = 0.toByte(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Byte = 0.toByte(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI8(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI8) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI8 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI8.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU16(
    @JvmField internal var `returnValue`: Short = 0.toShort(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Short = 0.toShort(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU16(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU16) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU16 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU16.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI16(
    @JvmField internal var `returnValue`: Short = 0.toShort(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Short = 0.toShort(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI16(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI16) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI16 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI16.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU32(
    @JvmField internal var `returnValue`: Int = 0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Int = 0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI32(
    @JvmField internal var `returnValue`: Int = 0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Int = 0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultU64(
    @JvmField internal var `returnValue`: Long = 0.toLong(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Long = 0.toLong(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultU64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultU64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteU64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultU64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultI64(
    @JvmField internal var `returnValue`: Long = 0.toLong(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Long = 0.toLong(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultI64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultI64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteI64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultI64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultF32(
    @JvmField internal var `returnValue`: Float = 0.0f,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Float = 0.0f,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultF32(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultF32) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteF32 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultF32.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultF64(
    @JvmField internal var `returnValue`: Double = 0.0,
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: Double = 0.0,
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultF64(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultF64) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteF64 : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultF64.UniffiByValue,)
}
@Structure.FieldOrder("returnValue", "callStatus")
internal open class UniffiForeignFutureResultRustBuffer(
    @JvmField internal var `returnValue`: RustBuffer.ByValue = RustBuffer.ByValue(),
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `returnValue`: RustBuffer.ByValue = RustBuffer.ByValue(),
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultRustBuffer(`returnValue`,`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultRustBuffer) {
        `returnValue` = other.`returnValue`
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteRustBuffer : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultRustBuffer.UniffiByValue,)
}
@Structure.FieldOrder("callStatus")
internal open class UniffiForeignFutureResultVoid(
    @JvmField internal var `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
) : Structure() {
    class UniffiByValue(
        `callStatus`: UniffiRustCallStatus.ByValue = UniffiRustCallStatus.ByValue(),
    ): UniffiForeignFutureResultVoid(`callStatus`,), Structure.ByValue

   internal fun uniffiSetValue(other: UniffiForeignFutureResultVoid) {
        `callStatus` = other.`callStatus`
    }

}
internal interface UniffiForeignFutureCompleteVoid : com.sun.jna.Callback {
    fun callback(`callbackData`: Long,`result`: UniffiForeignFutureResultVoid.UniffiByValue,)
}

internal object IntegrityCheckingUniffiLib {
    init {
        Native.register(IntegrityCheckingUniffiLib::class.java, findLibraryName(componentName = "zeex_core"))
        uniffiCheckContractApiVersion(this)
        uniffiCheckApiChecksums(this)
    }

    internal fun ensureInitialized() = Unit
    external fun ffi_zeex_core_uniffi_contract_version(
    ): Int

}

internal object UniffiLib {

    init {
        Native.register(UniffiLib::class.java, findLibraryName(componentName = "zeex_core"))
        uniffiEnsureInitialized()

    }

    internal fun ensureInitialized() = Unit
    external fun ffi_zeex_core_rustbuffer_alloc(`size`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_core_rustbuffer_from_bytes(`bytes`: ForeignBytes.ByValue,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_core_rustbuffer_free(`buf`: RustBuffer.ByValue,uniffi_out_err: Pointer,
    ): Unit
    external fun ffi_zeex_core_rustbuffer_reserve(`buf`: RustBuffer.ByValue,`additional`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_core_rust_future_poll_u8(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_u8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_u8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_u8(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_core_rust_future_poll_i8(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_i8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_i8(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_i8(`handle`: Long,uniffi_out_err: Pointer,
    ): Byte
    external fun ffi_zeex_core_rust_future_poll_u16(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_u16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_u16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_u16(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_core_rust_future_poll_i16(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_i16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_i16(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_i16(`handle`: Long,uniffi_out_err: Pointer,
    ): Short
    external fun ffi_zeex_core_rust_future_poll_u32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_u32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_u32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_u32(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_core_rust_future_poll_i32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_i32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_i32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_i32(`handle`: Long,uniffi_out_err: Pointer,
    ): Int
    external fun ffi_zeex_core_rust_future_poll_u64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_u64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_u64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_u64(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun ffi_zeex_core_rust_future_poll_i64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_i64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_i64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_i64(`handle`: Long,uniffi_out_err: Pointer,
    ): Long
    external fun ffi_zeex_core_rust_future_poll_f32(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_f32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_f32(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_f32(`handle`: Long,uniffi_out_err: Pointer,
    ): Float
    external fun ffi_zeex_core_rust_future_poll_f64(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_f64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_f64(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_f64(`handle`: Long,uniffi_out_err: Pointer,
    ): Double
    external fun ffi_zeex_core_rust_future_poll_rust_buffer(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_rust_buffer(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_rust_buffer(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_rust_buffer(`handle`: Long,uniffi_out_err: Pointer,
    ): RustBuffer.ByValue
    external fun ffi_zeex_core_rust_future_poll_void(`handle`: Long,`callback`: UniffiRustFutureContinuationCallback,`callbackData`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_cancel_void(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_free_void(`handle`: Long,
    ): Unit
    external fun ffi_zeex_core_rust_future_complete_void(`handle`: Long,uniffi_out_err: Pointer,
    ): Unit

}

private fun uniffiCheckContractApiVersion(lib: IntegrityCheckingUniffiLib) {

    val bindings_contract_version = 33

    val scaffolding_contract_version = lib.ffi_zeex_core_uniffi_contract_version()
    if (bindings_contract_version != scaffolding_contract_version) {
        throw RuntimeException("UniFFI contract version mismatch: try cleaning and rebuilding your project")
    }
}
@Suppress("UNUSED_PARAMETER")
private fun uniffiCheckApiChecksums(lib: IntegrityCheckingUniffiLib) {
}

public fun uniffiEnsureInitialized() {

    IntegrityCheckingUniffiLib.ensureInitialized()
    UniffiLib.ensureInitialized()
}

interface Disposable {
    fun destroy()
    companion object {
        fun destroy(vararg args: Any?) {
            for (arg in args) {
                when (arg) {
                    is Disposable -> arg.destroy()
                    is ArrayList<*> -> {
                        for (idx in arg.indices) {
                            val element = arg[idx]
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                    is Map<*, *> -> {
                        for (element in arg.values) {
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                    is Iterable<*> -> {
                        for (element in arg) {
                            if (element is Disposable) {
                                element.destroy()
                            }
                        }
                    }
                }
            }
        }
    }
}

inline fun <T : Disposable?, R> T.use(block: (T) -> R) =
    try {
        block(this)
    } finally {
        try {

            this?.destroy()
        } catch (e: Throwable) {

        }
    }

object UniffiWithHandle

object NoHandle

public object FfiConverterUShort: FfiConverter<UShort, Short> {
    override fun lift(value: Short): UShort {
        return value.toUShort()
    }

    fun lift(value: Int): UShort {
        return value.toUShort()
    }

    override fun read(buf: ByteBuffer): UShort {
        return lift(buf.getShort())
    }

    override fun lower(value: UShort): Short {
        return value.toShort()
    }

    override fun allocationSize(value: UShort) = 2UL

    override fun write(value: UShort, buf: ByteBuffer) {
        buf.putShort(value.toShort())
    }
}

public object FfiConverterUInt: FfiConverter<UInt, Int> {
    override fun lift(value: Int): UInt {
        return value.toUInt()
    }

    override fun read(buf: ByteBuffer): UInt {
        return lift(buf.getInt())
    }

    override fun lower(value: UInt): Int {
        return value.toInt()
    }

    override fun allocationSize(value: UInt) = 4UL

    override fun write(value: UInt, buf: ByteBuffer) {
        buf.putInt(value.toInt())
    }
}

public object FfiConverterULong: FfiConverter<ULong, Long> {
    override fun lift(value: Long): ULong {
        return value.toULong()
    }

    override fun read(buf: ByteBuffer): ULong {
        return lift(buf.getLong())
    }

    override fun lower(value: ULong): Long {
        return value.toLong()
    }

    override fun allocationSize(value: ULong) = 8UL

    override fun write(value: ULong, buf: ByteBuffer) {
        buf.putLong(value.toLong())
    }
}

public object FfiConverterBoolean: FfiConverter<Boolean, Byte> {
    override fun lift(value: Byte): Boolean {
        return value.toInt() != 0
    }

    override fun read(buf: ByteBuffer): Boolean {
        return lift(buf.get())
    }

    override fun lower(value: Boolean): Byte {
        return if (value) 1.toByte() else 0.toByte()
    }

    override fun allocationSize(value: Boolean) = 1UL

    override fun write(value: Boolean, buf: ByteBuffer) {
        buf.put(lower(value))
    }
}

public object FfiConverterString: FfiConverter<String, RustBuffer.ByValue> {

    override fun lift(value: RustBuffer.ByValue): String {
        try {
            val byteArr = ByteArray(value.len.toInt())
            checkNotNull(value.asByteBuffer()).get(byteArr)
            return byteArr.toString(Charsets.UTF_8)
        } finally {
            RustBuffer.free(value)
        }
    }

    override fun read(buf: ByteBuffer): String {
        val len = buf.getInt()
        val byteArr = ByteArray(len)
        buf.get(byteArr)
        return byteArr.toString(Charsets.UTF_8)
    }

    fun toUtf8(value: String): ByteBuffer {

        return Charsets.UTF_8.newEncoder().run {
            onMalformedInput(CodingErrorAction.REPORT)
            encode(CharBuffer.wrap(value))
        }
    }

    override fun lower(value: String): RustBuffer.ByValue {
        val byteBuf = toUtf8(value)

        val rbuf = RustBuffer.alloc(byteBuf.limit().toULong())
        checkNotNull(rbuf.asByteBuffer()).put(byteBuf)
        return rbuf
    }

    override fun allocationSize(value: String): ULong {
        val sizeForLength = 4UL
        val sizeForString = value.length.toULong() * 3UL
        return sizeForLength + sizeForString
    }

    override fun write(value: String, buf: ByteBuffer) {
        val byteBuf = toUtf8(value)
        buf.putInt(byteBuf.limit())
        buf.put(byteBuf)
    }
}

public object FfiConverterByteArray: FfiConverterRustBuffer<ByteArray> {
    override fun read(buf: ByteBuffer): ByteArray {
        val len = buf.getInt()
        val byteArr = ByteArray(len)
        buf.get(byteArr)
        return byteArr
    }
    override fun allocationSize(value: ByteArray): ULong {
        return 4UL + value.size.toULong()
    }
    override fun write(value: ByteArray, buf: ByteBuffer) {
        buf.putInt(value.size)
        buf.put(value)
    }
}

data class BreadcrumbSegment (
    var `name`: kotlin.String
    ,
    var `relativePath`: kotlin.String

){

    companion object
}

public object FfiConverterTypeBreadcrumbSegment: FfiConverterRustBuffer<BreadcrumbSegment> {
    override fun read(buf: ByteBuffer): BreadcrumbSegment {
        return BreadcrumbSegment(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
        )
    }

    override fun allocationSize(value: BreadcrumbSegment) = (
            FfiConverterString.allocationSize(value.`name`) +
            FfiConverterString.allocationSize(value.`relativePath`)
    )

    override fun write(value: BreadcrumbSegment, buf: ByteBuffer) {
            FfiConverterString.write(value.`name`, buf)
            FfiConverterString.write(value.`relativePath`, buf)
    }
}

data class ClosedTabRecord (
    var `previousTabId`: TabId
    ,
    var `relativePath`: kotlin.String

){

    companion object
}

public object FfiConverterTypeClosedTabRecord: FfiConverterRustBuffer<ClosedTabRecord> {
    override fun read(buf: ByteBuffer): ClosedTabRecord {
        return ClosedTabRecord(
            FfiConverterTypeTabId.read(buf),
            FfiConverterString.read(buf),
        )
    }

    override fun allocationSize(value: ClosedTabRecord) = (
            FfiConverterTypeTabId.allocationSize(value.`previousTabId`) +
            FfiConverterString.allocationSize(value.`relativePath`)
    )

    override fun write(value: ClosedTabRecord, buf: ByteBuffer) {
            FfiConverterTypeTabId.write(value.`previousTabId`, buf)
            FfiConverterString.write(value.`relativePath`, buf)
    }
}

data class ConflictPrompt (
    var `operation`: ConflictOperation
    ,
    var `sourceRelativePath`: kotlin.String
    ,
    var `destinationRelativePath`: kotlin.String
    ,
    var `sourceKind`: StorageEntryKind
    ,
    var `existingKind`: StorageEntryKind
    ,
    var `suggestedRenameRelativePath`: kotlin.String
    ,
    var `trashItemId`: TrashItemId?

){

    companion object
}

public object FfiConverterTypeConflictPrompt: FfiConverterRustBuffer<ConflictPrompt> {
    override fun read(buf: ByteBuffer): ConflictPrompt {
        return ConflictPrompt(
            FfiConverterTypeConflictOperation.read(buf),
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterTypeStorageEntryKind.read(buf),
            FfiConverterTypeStorageEntryKind.read(buf),
            FfiConverterString.read(buf),
            FfiConverterOptionalTypeTrashItemId.read(buf),
        )
    }

    override fun allocationSize(value: ConflictPrompt) = (
            FfiConverterTypeConflictOperation.allocationSize(value.`operation`) +
            FfiConverterString.allocationSize(value.`sourceRelativePath`) +
            FfiConverterString.allocationSize(value.`destinationRelativePath`) +
            FfiConverterTypeStorageEntryKind.allocationSize(value.`sourceKind`) +
            FfiConverterTypeStorageEntryKind.allocationSize(value.`existingKind`) +
            FfiConverterString.allocationSize(value.`suggestedRenameRelativePath`) +
            FfiConverterOptionalTypeTrashItemId.allocationSize(value.`trashItemId`)
    )

    override fun write(value: ConflictPrompt, buf: ByteBuffer) {
            FfiConverterTypeConflictOperation.write(value.`operation`, buf)
            FfiConverterString.write(value.`sourceRelativePath`, buf)
            FfiConverterString.write(value.`destinationRelativePath`, buf)
            FfiConverterTypeStorageEntryKind.write(value.`sourceKind`, buf)
            FfiConverterTypeStorageEntryKind.write(value.`existingKind`, buf)
            FfiConverterString.write(value.`suggestedRenameRelativePath`, buf)
            FfiConverterOptionalTypeTrashItemId.write(value.`trashItemId`, buf)
    }
}

data class ConflictResolution (
    var `policy`: ConflictPolicy
    ,
    var `applyToAll`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypeConflictResolution: FfiConverterRustBuffer<ConflictResolution> {
    override fun read(buf: ByteBuffer): ConflictResolution {
        return ConflictResolution(
            FfiConverterTypeConflictPolicy.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: ConflictResolution) = (
            FfiConverterTypeConflictPolicy.allocationSize(value.`policy`) +
            FfiConverterBoolean.allocationSize(value.`applyToAll`)
    )

    override fun write(value: ConflictResolution, buf: ByteBuffer) {
            FfiConverterTypeConflictPolicy.write(value.`policy`, buf)
            FfiConverterBoolean.write(value.`applyToAll`, buf)
    }
}

data class ContractVersion (
    var `major`: kotlin.UInt
    ,
    var `minor`: kotlin.UInt
    ,
    var `patch`: kotlin.UInt

){

    companion object
}

public object FfiConverterTypeContractVersion: FfiConverterRustBuffer<ContractVersion> {
    override fun read(buf: ByteBuffer): ContractVersion {
        return ContractVersion(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
        )
    }

    override fun allocationSize(value: ContractVersion) = (
            FfiConverterUInt.allocationSize(value.`major`) +
            FfiConverterUInt.allocationSize(value.`minor`) +
            FfiConverterUInt.allocationSize(value.`patch`)
    )

    override fun write(value: ContractVersion, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`major`, buf)
            FfiConverterUInt.write(value.`minor`, buf)
            FfiConverterUInt.write(value.`patch`, buf)
    }
}

data class CopyReport (
    var `sourceRelativePath`: kotlin.String
    ,
    var `destinationRelativePath`: kotlin.String
    ,
    var `filesCopied`: kotlin.ULong
    ,
    var `directoriesCreated`: kotlin.ULong
    ,
    var `bytesCopied`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeCopyReport: FfiConverterRustBuffer<CopyReport> {
    override fun read(buf: ByteBuffer): CopyReport {
        return CopyReport(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: CopyReport) = (
            FfiConverterString.allocationSize(value.`sourceRelativePath`) +
            FfiConverterString.allocationSize(value.`destinationRelativePath`) +
            FfiConverterULong.allocationSize(value.`filesCopied`) +
            FfiConverterULong.allocationSize(value.`directoriesCreated`) +
            FfiConverterULong.allocationSize(value.`bytesCopied`)
    )

    override fun write(value: CopyReport, buf: ByteBuffer) {
            FfiConverterString.write(value.`sourceRelativePath`, buf)
            FfiConverterString.write(value.`destinationRelativePath`, buf)
            FfiConverterULong.write(value.`filesCopied`, buf)
            FfiConverterULong.write(value.`directoriesCreated`, buf)
            FfiConverterULong.write(value.`bytesCopied`, buf)
    }
}

data class DirectoryPage (
    var `offset`: kotlin.UInt
    ,
    var `total`: kotlin.UInt
    ,
    var `revision`: kotlin.String
    ,
    var `nextOffset`: kotlin.UInt?
    ,
    var `entries`: List<StorageEntryMetadata>

){

    companion object
}

public object FfiConverterTypeDirectoryPage: FfiConverterRustBuffer<DirectoryPage> {
    override fun read(buf: ByteBuffer): DirectoryPage {
        return DirectoryPage(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterString.read(buf),
            FfiConverterOptionalUInt.read(buf),
            FfiConverterSequenceTypeStorageEntryMetadata.read(buf),
        )
    }

    override fun allocationSize(value: DirectoryPage) = (
            FfiConverterUInt.allocationSize(value.`offset`) +
            FfiConverterUInt.allocationSize(value.`total`) +
            FfiConverterString.allocationSize(value.`revision`) +
            FfiConverterOptionalUInt.allocationSize(value.`nextOffset`) +
            FfiConverterSequenceTypeStorageEntryMetadata.allocationSize(value.`entries`)
    )

    override fun write(value: DirectoryPage, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`offset`, buf)
            FfiConverterUInt.write(value.`total`, buf)
            FfiConverterString.write(value.`revision`, buf)
            FfiConverterOptionalUInt.write(value.`nextOffset`, buf)
            FfiConverterSequenceTypeStorageEntryMetadata.write(value.`entries`, buf)
    }
}

data class DirectoryRange (
    var `offset`: kotlin.UInt
    ,
    var `limit`: kotlin.UInt
    ,
    var `revision`: kotlin.String?

){

    companion object
}

public object FfiConverterTypeDirectoryRange: FfiConverterRustBuffer<DirectoryRange> {
    override fun read(buf: ByteBuffer): DirectoryRange {
        return DirectoryRange(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterOptionalString.read(buf),
        )
    }

    override fun allocationSize(value: DirectoryRange) = (
            FfiConverterUInt.allocationSize(value.`offset`) +
            FfiConverterUInt.allocationSize(value.`limit`) +
            FfiConverterOptionalString.allocationSize(value.`revision`)
    )

    override fun write(value: DirectoryRange, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`offset`, buf)
            FfiConverterUInt.write(value.`limit`, buf)
            FfiConverterOptionalString.write(value.`revision`, buf)
    }
}

data class FsChangeEvent (
    var `sequence`: kotlin.ULong
    ,
    var `originSessionId`: SessionId
    ,
    var `kind`: FsChangeKind
    ,
    var `affectedPaths`: List<kotlin.String>
    ,
    var `parentDirectories`: List<kotlin.String>

){

    companion object
}

public object FfiConverterTypeFsChangeEvent: FfiConverterRustBuffer<FsChangeEvent> {
    override fun read(buf: ByteBuffer): FsChangeEvent {
        return FsChangeEvent(
            FfiConverterULong.read(buf),
            FfiConverterTypeSessionId.read(buf),
            FfiConverterTypeFsChangeKind.read(buf),
            FfiConverterSequenceString.read(buf),
            FfiConverterSequenceString.read(buf),
        )
    }

    override fun allocationSize(value: FsChangeEvent) = (
            FfiConverterULong.allocationSize(value.`sequence`) +
            FfiConverterTypeSessionId.allocationSize(value.`originSessionId`) +
            FfiConverterTypeFsChangeKind.allocationSize(value.`kind`) +
            FfiConverterSequenceString.allocationSize(value.`affectedPaths`) +
            FfiConverterSequenceString.allocationSize(value.`parentDirectories`)
    )

    override fun write(value: FsChangeEvent, buf: ByteBuffer) {
            FfiConverterULong.write(value.`sequence`, buf)
            FfiConverterTypeSessionId.write(value.`originSessionId`, buf)
            FfiConverterTypeFsChangeKind.write(value.`kind`, buf)
            FfiConverterSequenceString.write(value.`affectedPaths`, buf)
            FfiConverterSequenceString.write(value.`parentDirectories`, buf)
    }
}

data class ImageChangeEvent (
    var `relativePath`: kotlin.String
    ,
    var `format`: ImageFormat
    ,
    var `width`: kotlin.UInt
    ,
    var `height`: kotlin.UInt
    ,
    var `fileSizeBytes`: kotlin.ULong
    ,
    var `revision`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeImageChangeEvent: FfiConverterRustBuffer<ImageChangeEvent> {
    override fun read(buf: ByteBuffer): ImageChangeEvent {
        return ImageChangeEvent(
            FfiConverterString.read(buf),
            FfiConverterTypeImageFormat.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: ImageChangeEvent) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterTypeImageFormat.allocationSize(value.`format`) +
            FfiConverterUInt.allocationSize(value.`width`) +
            FfiConverterUInt.allocationSize(value.`height`) +
            FfiConverterULong.allocationSize(value.`fileSizeBytes`) +
            FfiConverterULong.allocationSize(value.`revision`)
    )

    override fun write(value: ImageChangeEvent, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterTypeImageFormat.write(value.`format`, buf)
            FfiConverterUInt.write(value.`width`, buf)
            FfiConverterUInt.write(value.`height`, buf)
            FfiConverterULong.write(value.`fileSizeBytes`, buf)
            FfiConverterULong.write(value.`revision`, buf)
    }
}

data class ImageMetadata (
    var `relativePath`: kotlin.String
    ,
    var `format`: ImageFormat
    ,
    var `storedWidth`: kotlin.UInt
    ,
    var `storedHeight`: kotlin.UInt
    ,
    var `displayWidth`: kotlin.UInt
    ,
    var `displayHeight`: kotlin.UInt
    ,
    var `orientation`: ExifOrientation
    ,
    var `fileSizeBytes`: kotlin.ULong
    ,
    var `revision`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeImageMetadata: FfiConverterRustBuffer<ImageMetadata> {
    override fun read(buf: ByteBuffer): ImageMetadata {
        return ImageMetadata(
            FfiConverterString.read(buf),
            FfiConverterTypeImageFormat.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterTypeExifOrientation.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: ImageMetadata) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterTypeImageFormat.allocationSize(value.`format`) +
            FfiConverterUInt.allocationSize(value.`storedWidth`) +
            FfiConverterUInt.allocationSize(value.`storedHeight`) +
            FfiConverterUInt.allocationSize(value.`displayWidth`) +
            FfiConverterUInt.allocationSize(value.`displayHeight`) +
            FfiConverterTypeExifOrientation.allocationSize(value.`orientation`) +
            FfiConverterULong.allocationSize(value.`fileSizeBytes`) +
            FfiConverterULong.allocationSize(value.`revision`)
    )

    override fun write(value: ImageMetadata, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterTypeImageFormat.write(value.`format`, buf)
            FfiConverterUInt.write(value.`storedWidth`, buf)
            FfiConverterUInt.write(value.`storedHeight`, buf)
            FfiConverterUInt.write(value.`displayWidth`, buf)
            FfiConverterUInt.write(value.`displayHeight`, buf)
            FfiConverterTypeExifOrientation.write(value.`orientation`, buf)
            FfiConverterULong.write(value.`fileSizeBytes`, buf)
            FfiConverterULong.write(value.`revision`, buf)
    }
}

data class ImagePreview (
    var `width`: kotlin.UInt
    ,
    var `height`: kotlin.UInt
    ,
    var `rgbaBytes`: kotlin.ByteArray
    ,
    var `sourceWidth`: kotlin.UInt
    ,
    var `sourceHeight`: kotlin.UInt
    ,
    var `format`: ImageFormat
    ,
    var `revision`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeImagePreview: FfiConverterRustBuffer<ImagePreview> {
    override fun read(buf: ByteBuffer): ImagePreview {
        return ImagePreview(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterByteArray.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterTypeImageFormat.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: ImagePreview) = (
            FfiConverterUInt.allocationSize(value.`width`) +
            FfiConverterUInt.allocationSize(value.`height`) +
            FfiConverterByteArray.allocationSize(value.`rgbaBytes`) +
            FfiConverterUInt.allocationSize(value.`sourceWidth`) +
            FfiConverterUInt.allocationSize(value.`sourceHeight`) +
            FfiConverterTypeImageFormat.allocationSize(value.`format`) +
            FfiConverterULong.allocationSize(value.`revision`)
    )

    override fun write(value: ImagePreview, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`width`, buf)
            FfiConverterUInt.write(value.`height`, buf)
            FfiConverterByteArray.write(value.`rgbaBytes`, buf)
            FfiConverterUInt.write(value.`sourceWidth`, buf)
            FfiConverterUInt.write(value.`sourceHeight`, buf)
            FfiConverterTypeImageFormat.write(value.`format`, buf)
            FfiConverterULong.write(value.`revision`, buf)
    }
}

data class ImageRotationReport (
    var `relativePath`: kotlin.String
    ,
    var `format`: ImageFormat
    ,
    var `direction`: RotationDirection
    ,
    var `jpegRotationMode`: JpegRotationMode?
    ,
    var `width`: kotlin.UInt
    ,
    var `height`: kotlin.UInt
    ,
    var `orientation`: ExifOrientation
    ,
    var `fileSizeBytes`: kotlin.ULong
    ,
    var `revision`: kotlin.ULong
    ,
    var `invalidatedCacheEntries`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeImageRotationReport: FfiConverterRustBuffer<ImageRotationReport> {
    override fun read(buf: ByteBuffer): ImageRotationReport {
        return ImageRotationReport(
            FfiConverterString.read(buf),
            FfiConverterTypeImageFormat.read(buf),
            FfiConverterTypeRotationDirection.read(buf),
            FfiConverterOptionalTypeJpegRotationMode.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
            FfiConverterTypeExifOrientation.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: ImageRotationReport) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterTypeImageFormat.allocationSize(value.`format`) +
            FfiConverterTypeRotationDirection.allocationSize(value.`direction`) +
            FfiConverterOptionalTypeJpegRotationMode.allocationSize(value.`jpegRotationMode`) +
            FfiConverterUInt.allocationSize(value.`width`) +
            FfiConverterUInt.allocationSize(value.`height`) +
            FfiConverterTypeExifOrientation.allocationSize(value.`orientation`) +
            FfiConverterULong.allocationSize(value.`fileSizeBytes`) +
            FfiConverterULong.allocationSize(value.`revision`) +
            FfiConverterULong.allocationSize(value.`invalidatedCacheEntries`)
    )

    override fun write(value: ImageRotationReport, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterTypeImageFormat.write(value.`format`, buf)
            FfiConverterTypeRotationDirection.write(value.`direction`, buf)
            FfiConverterOptionalTypeJpegRotationMode.write(value.`jpegRotationMode`, buf)
            FfiConverterUInt.write(value.`width`, buf)
            FfiConverterUInt.write(value.`height`, buf)
            FfiConverterTypeExifOrientation.write(value.`orientation`, buf)
            FfiConverterULong.write(value.`fileSizeBytes`, buf)
            FfiConverterULong.write(value.`revision`, buf)
            FfiConverterULong.write(value.`invalidatedCacheEntries`, buf)
    }
}

data class MoveReport (
    var `sourceRelativePath`: kotlin.String
    ,
    var `destinationRelativePath`: kotlin.String
    ,
    var `usedStreamingFallback`: kotlin.Boolean
    ,
    var `filesMoved`: kotlin.ULong
    ,
    var `directoriesCreated`: kotlin.ULong
    ,
    var `bytesMoved`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeMoveReport: FfiConverterRustBuffer<MoveReport> {
    override fun read(buf: ByteBuffer): MoveReport {
        return MoveReport(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: MoveReport) = (
            FfiConverterString.allocationSize(value.`sourceRelativePath`) +
            FfiConverterString.allocationSize(value.`destinationRelativePath`) +
            FfiConverterBoolean.allocationSize(value.`usedStreamingFallback`) +
            FfiConverterULong.allocationSize(value.`filesMoved`) +
            FfiConverterULong.allocationSize(value.`directoriesCreated`) +
            FfiConverterULong.allocationSize(value.`bytesMoved`)
    )

    override fun write(value: MoveReport, buf: ByteBuffer) {
            FfiConverterString.write(value.`sourceRelativePath`, buf)
            FfiConverterString.write(value.`destinationRelativePath`, buf)
            FfiConverterBoolean.write(value.`usedStreamingFallback`, buf)
            FfiConverterULong.write(value.`filesMoved`, buf)
            FfiConverterULong.write(value.`directoriesCreated`, buf)
            FfiConverterULong.write(value.`bytesMoved`, buf)
    }
}

data class PcAccessTransportSettings (
    var `securityMode`: TransportSecurityMode
    ,
    var `bindHost`: kotlin.String
    ,
    var `port`: kotlin.UShort
    ,
    var `allowHttpOverrideAcknowledged`: kotlin.Boolean
    ,
    var `autoResetHttpToTlsOnDisable`: kotlin.Boolean
    ,
    var `autoResetHttpToTlsOnNetworkChange`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypePcAccessTransportSettings: FfiConverterRustBuffer<PcAccessTransportSettings> {
    override fun read(buf: ByteBuffer): PcAccessTransportSettings {
        return PcAccessTransportSettings(
            FfiConverterTypeTransportSecurityMode.read(buf),
            FfiConverterString.read(buf),
            FfiConverterUShort.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: PcAccessTransportSettings) = (
            FfiConverterTypeTransportSecurityMode.allocationSize(value.`securityMode`) +
            FfiConverterString.allocationSize(value.`bindHost`) +
            FfiConverterUShort.allocationSize(value.`port`) +
            FfiConverterBoolean.allocationSize(value.`allowHttpOverrideAcknowledged`) +
            FfiConverterBoolean.allocationSize(value.`autoResetHttpToTlsOnDisable`) +
            FfiConverterBoolean.allocationSize(value.`autoResetHttpToTlsOnNetworkChange`)
    )

    override fun write(value: PcAccessTransportSettings, buf: ByteBuffer) {
            FfiConverterTypeTransportSecurityMode.write(value.`securityMode`, buf)
            FfiConverterString.write(value.`bindHost`, buf)
            FfiConverterUShort.write(value.`port`, buf)
            FfiConverterBoolean.write(value.`allowHttpOverrideAcknowledged`, buf)
            FfiConverterBoolean.write(value.`autoResetHttpToTlsOnDisable`, buf)
            FfiConverterBoolean.write(value.`autoResetHttpToTlsOnNetworkChange`, buf)
    }
}

data class PcPairingCodeSnapshot (
    var `code`: kotlin.String
    ,
    var `createdAtUnixSecs`: kotlin.ULong
    ,
    var `expiresAtUnixSecs`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypePcPairingCodeSnapshot: FfiConverterRustBuffer<PcPairingCodeSnapshot> {
    override fun read(buf: ByteBuffer): PcPairingCodeSnapshot {
        return PcPairingCodeSnapshot(
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: PcPairingCodeSnapshot) = (
            FfiConverterString.allocationSize(value.`code`) +
            FfiConverterULong.allocationSize(value.`createdAtUnixSecs`) +
            FfiConverterULong.allocationSize(value.`expiresAtUnixSecs`)
    )

    override fun write(value: PcPairingCodeSnapshot, buf: ByteBuffer) {
            FfiConverterString.write(value.`code`, buf)
            FfiConverterULong.write(value.`createdAtUnixSecs`, buf)
            FfiConverterULong.write(value.`expiresAtUnixSecs`, buf)
    }
}

data class PcSessionInfo (
    var `sessionId`: SessionId
    ,
    var `clientLabel`: kotlin.String
    ,
    var `transportMode`: TransportSecurityMode
    ,
    var `createdAtUnixSecs`: kotlin.ULong
    ,
    var `lastHeartbeatUnixSecs`: kotlin.ULong
    ,
    var `wsConnected`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypePcSessionInfo: FfiConverterRustBuffer<PcSessionInfo> {
    override fun read(buf: ByteBuffer): PcSessionInfo {
        return PcSessionInfo(
            FfiConverterTypeSessionId.read(buf),
            FfiConverterString.read(buf),
            FfiConverterTypeTransportSecurityMode.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: PcSessionInfo) = (
            FfiConverterTypeSessionId.allocationSize(value.`sessionId`) +
            FfiConverterString.allocationSize(value.`clientLabel`) +
            FfiConverterTypeTransportSecurityMode.allocationSize(value.`transportMode`) +
            FfiConverterULong.allocationSize(value.`createdAtUnixSecs`) +
            FfiConverterULong.allocationSize(value.`lastHeartbeatUnixSecs`) +
            FfiConverterBoolean.allocationSize(value.`wsConnected`)
    )

    override fun write(value: PcSessionInfo, buf: ByteBuffer) {
            FfiConverterTypeSessionId.write(value.`sessionId`, buf)
            FfiConverterString.write(value.`clientLabel`, buf)
            FfiConverterTypeTransportSecurityMode.write(value.`transportMode`, buf)
            FfiConverterULong.write(value.`createdAtUnixSecs`, buf)
            FfiConverterULong.write(value.`lastHeartbeatUnixSecs`, buf)
            FfiConverterBoolean.write(value.`wsConnected`, buf)
    }
}

data class PreviewRequest (
    var `maxWidth`: kotlin.UInt
    ,
    var `maxHeight`: kotlin.UInt

){

    companion object
}

public object FfiConverterTypePreviewRequest: FfiConverterRustBuffer<PreviewRequest> {
    override fun read(buf: ByteBuffer): PreviewRequest {
        return PreviewRequest(
            FfiConverterUInt.read(buf),
            FfiConverterUInt.read(buf),
        )
    }

    override fun allocationSize(value: PreviewRequest) = (
            FfiConverterUInt.allocationSize(value.`maxWidth`) +
            FfiConverterUInt.allocationSize(value.`maxHeight`)
    )

    override fun write(value: PreviewRequest, buf: ByteBuffer) {
            FfiConverterUInt.write(value.`maxWidth`, buf)
            FfiConverterUInt.write(value.`maxHeight`, buf)
    }
}

data class ReadOnlyTextDocument (
    var `relativePath`: kotlin.String
    ,
    var `sizeBytes`: kotlin.ULong
    ,
    var `maxEditableBytes`: kotlin.ULong
    ,
    var `lineEnding`: LineEndingStyle
    ,
    var `hasUtf8Bom`: kotlin.Boolean
    ,
    var `readonly`: kotlin.Boolean
    ,
    var `modifiedUnixSecs`: kotlin.ULong?
    ,
    var `modifiedSubsecNanos`: kotlin.UInt?

){

    companion object
}

public object FfiConverterTypeReadOnlyTextDocument: FfiConverterRustBuffer<ReadOnlyTextDocument> {
    override fun read(buf: ByteBuffer): ReadOnlyTextDocument {
        return ReadOnlyTextDocument(
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterTypeLineEndingStyle.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterOptionalULong.read(buf),
            FfiConverterOptionalUInt.read(buf),
        )
    }

    override fun allocationSize(value: ReadOnlyTextDocument) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterULong.allocationSize(value.`sizeBytes`) +
            FfiConverterULong.allocationSize(value.`maxEditableBytes`) +
            FfiConverterTypeLineEndingStyle.allocationSize(value.`lineEnding`) +
            FfiConverterBoolean.allocationSize(value.`hasUtf8Bom`) +
            FfiConverterBoolean.allocationSize(value.`readonly`) +
            FfiConverterOptionalULong.allocationSize(value.`modifiedUnixSecs`) +
            FfiConverterOptionalUInt.allocationSize(value.`modifiedSubsecNanos`)
    )

    override fun write(value: ReadOnlyTextDocument, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterULong.write(value.`sizeBytes`, buf)
            FfiConverterULong.write(value.`maxEditableBytes`, buf)
            FfiConverterTypeLineEndingStyle.write(value.`lineEnding`, buf)
            FfiConverterBoolean.write(value.`hasUtf8Bom`, buf)
            FfiConverterBoolean.write(value.`readonly`, buf)
            FfiConverterOptionalULong.write(value.`modifiedUnixSecs`, buf)
            FfiConverterOptionalUInt.write(value.`modifiedSubsecNanos`, buf)
    }
}

data class SelectionState (
    var `selectedPaths`: List<kotlin.String>

){

    companion object
}

public object FfiConverterTypeSelectionState: FfiConverterRustBuffer<SelectionState> {
    override fun read(buf: ByteBuffer): SelectionState {
        return SelectionState(
            FfiConverterSequenceString.read(buf),
        )
    }

    override fun allocationSize(value: SelectionState) = (
            FfiConverterSequenceString.allocationSize(value.`selectedPaths`)
    )

    override fun write(value: SelectionState, buf: ByteBuffer) {
            FfiConverterSequenceString.write(value.`selectedPaths`, buf)
    }
}

data class SessionClipboard (
    var `mode`: ClipboardMode
    ,
    var `entries`: List<kotlin.String>

){

    companion object
}

public object FfiConverterTypeSessionClipboard: FfiConverterRustBuffer<SessionClipboard> {
    override fun read(buf: ByteBuffer): SessionClipboard {
        return SessionClipboard(
            FfiConverterTypeClipboardMode.read(buf),
            FfiConverterSequenceString.read(buf),
        )
    }

    override fun allocationSize(value: SessionClipboard) = (
            FfiConverterTypeClipboardMode.allocationSize(value.`mode`) +
            FfiConverterSequenceString.allocationSize(value.`entries`)
    )

    override fun write(value: SessionClipboard, buf: ByteBuffer) {
            FfiConverterTypeClipboardMode.write(value.`mode`, buf)
            FfiConverterSequenceString.write(value.`entries`, buf)
    }
}

data class SessionContextActions (
    var `folderActions`: List<FolderContextAction>
    ,
    var `selectionActions`: List<SelectionContextAction>

){

    companion object
}

public object FfiConverterTypeSessionContextActions: FfiConverterRustBuffer<SessionContextActions> {
    override fun read(buf: ByteBuffer): SessionContextActions {
        return SessionContextActions(
            FfiConverterSequenceTypeFolderContextAction.read(buf),
            FfiConverterSequenceTypeSelectionContextAction.read(buf),
        )
    }

    override fun allocationSize(value: SessionContextActions) = (
            FfiConverterSequenceTypeFolderContextAction.allocationSize(value.`folderActions`) +
            FfiConverterSequenceTypeSelectionContextAction.allocationSize(value.`selectionActions`)
    )

    override fun write(value: SessionContextActions, buf: ByteBuffer) {
            FfiConverterSequenceTypeFolderContextAction.write(value.`folderActions`, buf)
            FfiConverterSequenceTypeSelectionContextAction.write(value.`selectionActions`, buf)
    }
}

data class SessionSnapshot (
    var `sessionId`: SessionId
    ,
    var `clientKind`: ClientKind
    ,
    var `activeTabId`: TabId
    ,
    var `tabs`: List<TabSnapshot>
    ,
    var `closedTabs`: List<ClosedTabRecord>
    ,
    var `clipboard`: SessionClipboard?
    ,
    var `contextActions`: SessionContextActions
    ,
    var `pendingEventsCount`: kotlin.UInt

){

    companion object
}

public object FfiConverterTypeSessionSnapshot: FfiConverterRustBuffer<SessionSnapshot> {
    override fun read(buf: ByteBuffer): SessionSnapshot {
        return SessionSnapshot(
            FfiConverterTypeSessionId.read(buf),
            FfiConverterTypeClientKind.read(buf),
            FfiConverterTypeTabId.read(buf),
            FfiConverterSequenceTypeTabSnapshot.read(buf),
            FfiConverterSequenceTypeClosedTabRecord.read(buf),
            FfiConverterOptionalTypeSessionClipboard.read(buf),
            FfiConverterTypeSessionContextActions.read(buf),
            FfiConverterUInt.read(buf),
        )
    }

    override fun allocationSize(value: SessionSnapshot) = (
            FfiConverterTypeSessionId.allocationSize(value.`sessionId`) +
            FfiConverterTypeClientKind.allocationSize(value.`clientKind`) +
            FfiConverterTypeTabId.allocationSize(value.`activeTabId`) +
            FfiConverterSequenceTypeTabSnapshot.allocationSize(value.`tabs`) +
            FfiConverterSequenceTypeClosedTabRecord.allocationSize(value.`closedTabs`) +
            FfiConverterOptionalTypeSessionClipboard.allocationSize(value.`clipboard`) +
            FfiConverterTypeSessionContextActions.allocationSize(value.`contextActions`) +
            FfiConverterUInt.allocationSize(value.`pendingEventsCount`)
    )

    override fun write(value: SessionSnapshot, buf: ByteBuffer) {
            FfiConverterTypeSessionId.write(value.`sessionId`, buf)
            FfiConverterTypeClientKind.write(value.`clientKind`, buf)
            FfiConverterTypeTabId.write(value.`activeTabId`, buf)
            FfiConverterSequenceTypeTabSnapshot.write(value.`tabs`, buf)
            FfiConverterSequenceTypeClosedTabRecord.write(value.`closedTabs`, buf)
            FfiConverterOptionalTypeSessionClipboard.write(value.`clipboard`, buf)
            FfiConverterTypeSessionContextActions.write(value.`contextActions`, buf)
            FfiConverterUInt.write(value.`pendingEventsCount`, buf)
    }
}

data class StorageEntryMetadata (
    var `name`: kotlin.String
    ,
    var `relativePath`: kotlin.String
    ,
    var `kind`: StorageEntryKind
    ,
    var `sizeBytes`: kotlin.ULong
    ,
    var `modifiedUnixSecs`: kotlin.ULong?
    ,
    var `readonly`: kotlin.Boolean

){

    companion object
}

public object FfiConverterTypeStorageEntryMetadata: FfiConverterRustBuffer<StorageEntryMetadata> {
    override fun read(buf: ByteBuffer): StorageEntryMetadata {
        return StorageEntryMetadata(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterTypeStorageEntryKind.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterOptionalULong.read(buf),
            FfiConverterBoolean.read(buf),
        )
    }

    override fun allocationSize(value: StorageEntryMetadata) = (
            FfiConverterString.allocationSize(value.`name`) +
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterTypeStorageEntryKind.allocationSize(value.`kind`) +
            FfiConverterULong.allocationSize(value.`sizeBytes`) +
            FfiConverterOptionalULong.allocationSize(value.`modifiedUnixSecs`) +
            FfiConverterBoolean.allocationSize(value.`readonly`)
    )

    override fun write(value: StorageEntryMetadata, buf: ByteBuffer) {
            FfiConverterString.write(value.`name`, buf)
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterTypeStorageEntryKind.write(value.`kind`, buf)
            FfiConverterULong.write(value.`sizeBytes`, buf)
            FfiConverterOptionalULong.write(value.`modifiedUnixSecs`, buf)
            FfiConverterBoolean.write(value.`readonly`, buf)
    }
}

data class TabSnapshot (
    var `tabId`: TabId
    ,
    var `currentPath`: kotlin.String
    ,
    var `breadcrumbs`: List<BreadcrumbSegment>
    ,
    var `selection`: SelectionState

){

    companion object
}

public object FfiConverterTypeTabSnapshot: FfiConverterRustBuffer<TabSnapshot> {
    override fun read(buf: ByteBuffer): TabSnapshot {
        return TabSnapshot(
            FfiConverterTypeTabId.read(buf),
            FfiConverterString.read(buf),
            FfiConverterSequenceTypeBreadcrumbSegment.read(buf),
            FfiConverterTypeSelectionState.read(buf),
        )
    }

    override fun allocationSize(value: TabSnapshot) = (
            FfiConverterTypeTabId.allocationSize(value.`tabId`) +
            FfiConverterString.allocationSize(value.`currentPath`) +
            FfiConverterSequenceTypeBreadcrumbSegment.allocationSize(value.`breadcrumbs`) +
            FfiConverterTypeSelectionState.allocationSize(value.`selection`)
    )

    override fun write(value: TabSnapshot, buf: ByteBuffer) {
            FfiConverterTypeTabId.write(value.`tabId`, buf)
            FfiConverterString.write(value.`currentPath`, buf)
            FfiConverterSequenceTypeBreadcrumbSegment.write(value.`breadcrumbs`, buf)
            FfiConverterTypeSelectionState.write(value.`selection`, buf)
    }
}

data class TextEditorSnapshot (
    var `relativePath`: kotlin.String
    ,
    var `content`: kotlin.String
    ,
    var `lineEnding`: LineEndingStyle
    ,
    var `hasUtf8Bom`: kotlin.Boolean
    ,
    var `revision`: TextRevision
    ,
    var `isDirty`: kotlin.Boolean
    ,
    var `canUndo`: kotlin.Boolean
    ,
    var `canRedo`: kotlin.Boolean
    ,
    var `undoDepth`: kotlin.ULong
    ,
    var `redoDepth`: kotlin.ULong

){

    companion object
}

public object FfiConverterTypeTextEditorSnapshot: FfiConverterRustBuffer<TextEditorSnapshot> {
    override fun read(buf: ByteBuffer): TextEditorSnapshot {
        return TextEditorSnapshot(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterTypeLineEndingStyle.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterTypeTextRevision.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
        )
    }

    override fun allocationSize(value: TextEditorSnapshot) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterString.allocationSize(value.`content`) +
            FfiConverterTypeLineEndingStyle.allocationSize(value.`lineEnding`) +
            FfiConverterBoolean.allocationSize(value.`hasUtf8Bom`) +
            FfiConverterTypeTextRevision.allocationSize(value.`revision`) +
            FfiConverterBoolean.allocationSize(value.`isDirty`) +
            FfiConverterBoolean.allocationSize(value.`canUndo`) +
            FfiConverterBoolean.allocationSize(value.`canRedo`) +
            FfiConverterULong.allocationSize(value.`undoDepth`) +
            FfiConverterULong.allocationSize(value.`redoDepth`)
    )

    override fun write(value: TextEditorSnapshot, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterString.write(value.`content`, buf)
            FfiConverterTypeLineEndingStyle.write(value.`lineEnding`, buf)
            FfiConverterBoolean.write(value.`hasUtf8Bom`, buf)
            FfiConverterTypeTextRevision.write(value.`revision`, buf)
            FfiConverterBoolean.write(value.`isDirty`, buf)
            FfiConverterBoolean.write(value.`canUndo`, buf)
            FfiConverterBoolean.write(value.`canRedo`, buf)
            FfiConverterULong.write(value.`undoDepth`, buf)
            FfiConverterULong.write(value.`redoDepth`, buf)
    }
}

data class TextRevision (
    var `contentHash`: kotlin.String
    ,
    var `sizeBytes`: kotlin.ULong
    ,
    var `modifiedUnixSecs`: kotlin.ULong?
    ,
    var `modifiedSubsecNanos`: kotlin.UInt?

){

    companion object
}

public object FfiConverterTypeTextRevision: FfiConverterRustBuffer<TextRevision> {
    override fun read(buf: ByteBuffer): TextRevision {
        return TextRevision(
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterOptionalULong.read(buf),
            FfiConverterOptionalUInt.read(buf),
        )
    }

    override fun allocationSize(value: TextRevision) = (
            FfiConverterString.allocationSize(value.`contentHash`) +
            FfiConverterULong.allocationSize(value.`sizeBytes`) +
            FfiConverterOptionalULong.allocationSize(value.`modifiedUnixSecs`) +
            FfiConverterOptionalUInt.allocationSize(value.`modifiedSubsecNanos`)
    )

    override fun write(value: TextRevision, buf: ByteBuffer) {
            FfiConverterString.write(value.`contentHash`, buf)
            FfiConverterULong.write(value.`sizeBytes`, buf)
            FfiConverterOptionalULong.write(value.`modifiedUnixSecs`, buf)
            FfiConverterOptionalUInt.write(value.`modifiedSubsecNanos`, buf)
    }
}

data class TextSaveReport (
    var `relativePath`: kotlin.String
    ,
    var `bytesWritten`: kotlin.ULong
    ,
    var `lineEnding`: LineEndingStyle
    ,
    var `hasUtf8Bom`: kotlin.Boolean
    ,
    var `revision`: TextRevision

){

    companion object
}

public object FfiConverterTypeTextSaveReport: FfiConverterRustBuffer<TextSaveReport> {
    override fun read(buf: ByteBuffer): TextSaveReport {
        return TextSaveReport(
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterTypeLineEndingStyle.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterTypeTextRevision.read(buf),
        )
    }

    override fun allocationSize(value: TextSaveReport) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterULong.allocationSize(value.`bytesWritten`) +
            FfiConverterTypeLineEndingStyle.allocationSize(value.`lineEnding`) +
            FfiConverterBoolean.allocationSize(value.`hasUtf8Bom`) +
            FfiConverterTypeTextRevision.allocationSize(value.`revision`)
    )

    override fun write(value: TextSaveReport, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterULong.write(value.`bytesWritten`, buf)
            FfiConverterTypeLineEndingStyle.write(value.`lineEnding`, buf)
            FfiConverterBoolean.write(value.`hasUtf8Bom`, buf)
            FfiConverterTypeTextRevision.write(value.`revision`, buf)
    }
}

data class TextWindow (
    var `relativePath`: kotlin.String
    ,
    var `content`: kotlin.String
    ,
    var `byteOffset`: kotlin.ULong
    ,
    var `nextByteOffset`: kotlin.ULong
    ,
    var `bytesConsumed`: kotlin.ULong
    ,
    var `totalBytes`: kotlin.ULong
    ,
    var `hasMore`: kotlin.Boolean
    ,
    var `hasUtf8Bom`: kotlin.Boolean
    ,
    var `lineEnding`: LineEndingStyle

){

    companion object
}

public object FfiConverterTypeTextWindow: FfiConverterRustBuffer<TextWindow> {
    override fun read(buf: ByteBuffer): TextWindow {
        return TextWindow(
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterBoolean.read(buf),
            FfiConverterTypeLineEndingStyle.read(buf),
        )
    }

    override fun allocationSize(value: TextWindow) = (
            FfiConverterString.allocationSize(value.`relativePath`) +
            FfiConverterString.allocationSize(value.`content`) +
            FfiConverterULong.allocationSize(value.`byteOffset`) +
            FfiConverterULong.allocationSize(value.`nextByteOffset`) +
            FfiConverterULong.allocationSize(value.`bytesConsumed`) +
            FfiConverterULong.allocationSize(value.`totalBytes`) +
            FfiConverterBoolean.allocationSize(value.`hasMore`) +
            FfiConverterBoolean.allocationSize(value.`hasUtf8Bom`) +
            FfiConverterTypeLineEndingStyle.allocationSize(value.`lineEnding`)
    )

    override fun write(value: TextWindow, buf: ByteBuffer) {
            FfiConverterString.write(value.`relativePath`, buf)
            FfiConverterString.write(value.`content`, buf)
            FfiConverterULong.write(value.`byteOffset`, buf)
            FfiConverterULong.write(value.`nextByteOffset`, buf)
            FfiConverterULong.write(value.`bytesConsumed`, buf)
            FfiConverterULong.write(value.`totalBytes`, buf)
            FfiConverterBoolean.write(value.`hasMore`, buf)
            FfiConverterBoolean.write(value.`hasUtf8Bom`, buf)
            FfiConverterTypeLineEndingStyle.write(value.`lineEnding`, buf)
    }
}

data class TrashItemMetadata (
    var `id`: TrashItemId
    ,
    var `originalRelativePath`: kotlin.String
    ,
    var `originalName`: kotlin.String
    ,
    var `kind`: StorageEntryKind
    ,
    var `sizeBytes`: kotlin.ULong
    ,
    var `deletedUnixSecs`: kotlin.ULong
    ,
    var `reason`: TrashReason

){

    companion object
}

public object FfiConverterTypeTrashItemMetadata: FfiConverterRustBuffer<TrashItemMetadata> {
    override fun read(buf: ByteBuffer): TrashItemMetadata {
        return TrashItemMetadata(
            FfiConverterTypeTrashItemId.read(buf),
            FfiConverterString.read(buf),
            FfiConverterString.read(buf),
            FfiConverterTypeStorageEntryKind.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterULong.read(buf),
            FfiConverterTypeTrashReason.read(buf),
        )
    }

    override fun allocationSize(value: TrashItemMetadata) = (
            FfiConverterTypeTrashItemId.allocationSize(value.`id`) +
            FfiConverterString.allocationSize(value.`originalRelativePath`) +
            FfiConverterString.allocationSize(value.`originalName`) +
            FfiConverterTypeStorageEntryKind.allocationSize(value.`kind`) +
            FfiConverterULong.allocationSize(value.`sizeBytes`) +
            FfiConverterULong.allocationSize(value.`deletedUnixSecs`) +
            FfiConverterTypeTrashReason.allocationSize(value.`reason`)
    )

    override fun write(value: TrashItemMetadata, buf: ByteBuffer) {
            FfiConverterTypeTrashItemId.write(value.`id`, buf)
            FfiConverterString.write(value.`originalRelativePath`, buf)
            FfiConverterString.write(value.`originalName`, buf)
            FfiConverterTypeStorageEntryKind.write(value.`kind`, buf)
            FfiConverterULong.write(value.`sizeBytes`, buf)
            FfiConverterULong.write(value.`deletedUnixSecs`, buf)
            FfiConverterTypeTrashReason.write(value.`reason`, buf)
    }
}

sealed class BackActionOutcome {

    object SelectionCleared : BackActionOutcome()

    data class NavigatedUp(
        val `path`: kotlin.String) : BackActionOutcome()

    {

        companion object
    }

    object AtRoot : BackActionOutcome()

    companion object
}

public object FfiConverterTypeBackActionOutcome : FfiConverterRustBuffer<BackActionOutcome>{
    override fun read(buf: ByteBuffer): BackActionOutcome {
        return when(buf.getInt()) {
            1 -> BackActionOutcome.SelectionCleared
            2 -> BackActionOutcome.NavigatedUp(
                FfiConverterString.read(buf),
                )
            3 -> BackActionOutcome.AtRoot
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: BackActionOutcome): ULong = when(value) {
        is BackActionOutcome.SelectionCleared -> {

            (
                4UL
            )
        }
        is BackActionOutcome.NavigatedUp -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is BackActionOutcome.AtRoot -> {

            (
                4UL
            )
        }
    }

    override fun write(value: BackActionOutcome, buf: ByteBuffer) {
        when(value) {
            is BackActionOutcome.SelectionCleared -> {
                buf.putInt(1)
                Unit
            }
            is BackActionOutcome.NavigatedUp -> {
                buf.putInt(2)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is BackActionOutcome.AtRoot -> {
                buf.putInt(3)
                Unit
            }
        }.let {  }
    }
}

enum class ClientKind {

    ANDROID,
    PC_NATIVE,
    CLI;

    companion object
}

public object FfiConverterTypeClientKind: FfiConverterRustBuffer<ClientKind> {
    override fun read(buf: ByteBuffer) = try {
        ClientKind.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ClientKind) = 4UL

    override fun write(value: ClientKind, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class ClipboardMode {

    COPY,
    CUT;

    companion object
}

public object FfiConverterTypeClipboardMode: FfiConverterRustBuffer<ClipboardMode> {
    override fun read(buf: ByteBuffer) = try {
        ClipboardMode.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ClipboardMode) = 4UL

    override fun write(value: ClipboardMode, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class ConflictActualState {

    object Deleted : ConflictActualState()

    data class Modified(
        val `revision`: com.zeex.core.uniffi.contracts.TextRevision) : ConflictActualState()

    {

        companion object
    }

    data class ModifiedTooLarge(
        val `sizeBytes`: kotlin.ULong,
        val `modifiedUnixSecs`: kotlin.ULong?,
        val `modifiedSubsecNanos`: kotlin.UInt?) : ConflictActualState()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeConflictActualState : FfiConverterRustBuffer<ConflictActualState>{
    override fun read(buf: ByteBuffer): ConflictActualState {
        return when(buf.getInt()) {
            1 -> ConflictActualState.Deleted
            2 -> ConflictActualState.Modified(
                FfiConverterTypeTextRevision.read(buf),
                )
            3 -> ConflictActualState.ModifiedTooLarge(
                FfiConverterULong.read(buf),
                FfiConverterOptionalULong.read(buf),
                FfiConverterOptionalUInt.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: ConflictActualState): ULong = when(value) {
        is ConflictActualState.Deleted -> {

            (
                4UL
            )
        }
        is ConflictActualState.Modified -> {

            (
                4UL
                + FfiConverterTypeTextRevision.allocationSize(value.`revision`)
            )
        }
        is ConflictActualState.ModifiedTooLarge -> {

            (
                4UL
                + FfiConverterULong.allocationSize(value.`sizeBytes`)
                + FfiConverterOptionalULong.allocationSize(value.`modifiedUnixSecs`)
                + FfiConverterOptionalUInt.allocationSize(value.`modifiedSubsecNanos`)
            )
        }
    }

    override fun write(value: ConflictActualState, buf: ByteBuffer) {
        when(value) {
            is ConflictActualState.Deleted -> {
                buf.putInt(1)
                Unit
            }
            is ConflictActualState.Modified -> {
                buf.putInt(2)
                FfiConverterTypeTextRevision.write(value.`revision`, buf)
                Unit
            }
            is ConflictActualState.ModifiedTooLarge -> {
                buf.putInt(3)
                FfiConverterULong.write(value.`sizeBytes`, buf)
                FfiConverterOptionalULong.write(value.`modifiedUnixSecs`, buf)
                FfiConverterOptionalUInt.write(value.`modifiedSubsecNanos`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class ConflictOperation {

    COPY,
    MOVE,
    RESTORE;

    companion object
}

public object FfiConverterTypeConflictOperation: FfiConverterRustBuffer<ConflictOperation> {
    override fun read(buf: ByteBuffer) = try {
        ConflictOperation.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ConflictOperation) = 4UL

    override fun write(value: ConflictOperation, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class ConflictPolicy {

    OVERWRITE,
    SKIP,
    RENAME;

    companion object
}

public object FfiConverterTypeConflictPolicy: FfiConverterRustBuffer<ConflictPolicy> {
    override fun read(buf: ByteBuffer) = try {
        ConflictPolicy.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ConflictPolicy) = 4UL

    override fun write(value: ConflictPolicy, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class ContextAction {

    OPEN,
    CREATE_DIRECTORY,
    CREATE_FILE,
    COPY,
    MOVE,
    RENAME,
    DELETE,
    EDIT_TEXT,
    EDIT_IMAGE,
    OPEN_IN_NEW_TAB,
    CLOSE_TAB,
    RESTORE;

    companion object
}

public object FfiConverterTypeContextAction: FfiConverterRustBuffer<ContextAction> {
    override fun read(buf: ByteBuffer) = try {
        ContextAction.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ContextAction) = 4UL

    override fun write(value: ContextAction, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class CoreCommand {

    object GetContractVersion : CoreCommand()

    data class OpenTab(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class CloseTab(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId) : CoreCommand()

    {

        companion object
    }

    data class ListDirectory(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class CreateFile(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class CreateDirectory(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class RenameEntry(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `fromPath`: kotlin.String,
        val `toPath`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class SetClipboard(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `mode`: com.zeex.core.uniffi.contracts.ClipboardMode,
        val `paths`: List<kotlin.String>) : CoreCommand()

    {

        companion object
    }

    data class ClearClipboard(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class CopyEntries(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `sources`: List<kotlin.String>,
        val `destinationDir`: kotlin.String,
        val `conflictResolution`: com.zeex.core.uniffi.contracts.ConflictResolution?) : CoreCommand()

    {

        companion object
    }

    data class MoveEntries(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `sources`: List<kotlin.String>,
        val `destinationDir`: kotlin.String,
        val `conflictResolution`: com.zeex.core.uniffi.contracts.ConflictResolution?) : CoreCommand()

    {

        companion object
    }

    data class PasteClipboard(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `destinationDir`: kotlin.String,
        val `conflictResolution`: com.zeex.core.uniffi.contracts.ConflictResolution?) : CoreCommand()

    {

        companion object
    }

    data class MoveToTrash(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `paths`: List<kotlin.String>) : CoreCommand()

    {

        companion object
    }

    data class ListTrash(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class RestoreFromTrash(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `itemIds`: List<com.zeex.core.uniffi.contracts.TrashItemId>,
        val `conflictResolution`: com.zeex.core.uniffi.contracts.ConflictResolution?) : CoreCommand()

    {

        companion object
    }

    data class DeleteTrashItemPermanently(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `itemId`: com.zeex.core.uniffi.contracts.TrashItemId) : CoreCommand()

    {

        companion object
    }

    data class EmptyTrash(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class ResolveConflict(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `conflictId`: kotlin.String,
        val `resolution`: com.zeex.core.uniffi.contracts.ConflictResolution) : CoreCommand()

    {

        companion object
    }

    data class CancelConflict(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `conflictId`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class InspectImage(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class LoadImagePreview(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String,
        val `request`: com.zeex.core.uniffi.contracts.PreviewRequest) : CoreCommand()

    {

        companion object
    }

    data class RotateImage(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String,
        val `direction`: com.zeex.core.uniffi.contracts.RotationDirection) : CoreCommand()

    {

        companion object
    }

    data class OpenTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String,
        val `maxEditableBytes`: kotlin.ULong?,
        val `windowBytes`: kotlin.ULong?) : CoreCommand()

    {

        companion object
    }

    data class ReadTextWindow(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `path`: kotlin.String,
        val `offsetBytes`: kotlin.ULong,
        val `maxBytes`: kotlin.ULong?) : CoreCommand()

    {

        companion object
    }

    data class UpdateTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String,
        val `content`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class UndoTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class RedoTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class SaveTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String,
        val `mode`: com.zeex.core.uniffi.contracts.TextDocumentSaveMode) : CoreCommand()

    {

        companion object
    }

    data class CloseTextDocument(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class UpdatePcAccessTransport(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `settings`: com.zeex.core.uniffi.contracts.PcAccessTransportSettings) : CoreCommand()

    {

        companion object
    }

    data class ResetPcAccessTransport(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class IssuePcPairingCode(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class ApprovePcQrPairing(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `challengeId`: kotlin.String,
        val `verificationNonce`: kotlin.String,
        val `clientLabel`: kotlin.String?) : CoreCommand()

    {

        companion object
    }

    data class RejectPcQrPairing(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `challengeId`: kotlin.String) : CoreCommand()

    {

        companion object
    }

    data class ListPcSessions(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class RevokePcSession(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `targetSessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class RevokeAllPcSessions(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class Session(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `action`: com.zeex.core.uniffi.contracts.SessionAction) : CoreCommand()

    {

        companion object
    }

    data class DrainSessionEvents(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId) : CoreCommand()

    {

        companion object
    }

    data class ListDirectoryRange(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `path`: kotlin.String,
        val `range`: com.zeex.core.uniffi.contracts.DirectoryRange) : CoreCommand()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeCoreCommand : FfiConverterRustBuffer<CoreCommand>{
    override fun read(buf: ByteBuffer): CoreCommand {
        return when(buf.getInt()) {
            1 -> CoreCommand.GetContractVersion
            2 -> CoreCommand.OpenTab(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> CoreCommand.CloseTab(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                )
            4 -> CoreCommand.ListDirectory(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                )
            5 -> CoreCommand.CreateFile(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            6 -> CoreCommand.CreateDirectory(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            7 -> CoreCommand.RenameEntry(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            8 -> CoreCommand.SetClipboard(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeClipboardMode.read(buf),
                FfiConverterSequenceString.read(buf),
                )
            9 -> CoreCommand.ClearClipboard(
                FfiConverterTypeSessionId.read(buf),
                )
            10 -> CoreCommand.CopyEntries(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceString.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalTypeConflictResolution.read(buf),
                )
            11 -> CoreCommand.MoveEntries(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceString.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalTypeConflictResolution.read(buf),
                )
            12 -> CoreCommand.PasteClipboard(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalTypeConflictResolution.read(buf),
                )
            13 -> CoreCommand.MoveToTrash(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceString.read(buf),
                )
            14 -> CoreCommand.ListTrash(
                FfiConverterTypeSessionId.read(buf),
                )
            15 -> CoreCommand.RestoreFromTrash(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeTrashItemId.read(buf),
                FfiConverterOptionalTypeConflictResolution.read(buf),
                )
            16 -> CoreCommand.DeleteTrashItemPermanently(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTrashItemId.read(buf),
                )
            17 -> CoreCommand.EmptyTrash(
                FfiConverterTypeSessionId.read(buf),
                )
            18 -> CoreCommand.ResolveConflict(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeConflictResolution.read(buf),
                )
            19 -> CoreCommand.CancelConflict(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            20 -> CoreCommand.InspectImage(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            21 -> CoreCommand.LoadImagePreview(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypePreviewRequest.read(buf),
                )
            22 -> CoreCommand.RotateImage(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeRotationDirection.read(buf),
                )
            23 -> CoreCommand.OpenTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalULong.read(buf),
                FfiConverterOptionalULong.read(buf),
                )
            24 -> CoreCommand.ReadTextWindow(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterULong.read(buf),
                FfiConverterOptionalULong.read(buf),
                )
            25 -> CoreCommand.UpdateTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            26 -> CoreCommand.UndoTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            27 -> CoreCommand.RedoTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            28 -> CoreCommand.SaveTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeTextDocumentSaveMode.read(buf),
                )
            29 -> CoreCommand.CloseTextDocument(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            30 -> CoreCommand.UpdatePcAccessTransport(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypePcAccessTransportSettings.read(buf),
                )
            31 -> CoreCommand.ResetPcAccessTransport(
                FfiConverterTypeSessionId.read(buf),
                )
            32 -> CoreCommand.IssuePcPairingCode(
                FfiConverterTypeSessionId.read(buf),
                )
            33 -> CoreCommand.ApprovePcQrPairing(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalString.read(buf),
                )
            34 -> CoreCommand.RejectPcQrPairing(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            35 -> CoreCommand.ListPcSessions(
                FfiConverterTypeSessionId.read(buf),
                )
            36 -> CoreCommand.RevokePcSession(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeSessionId.read(buf),
                )
            37 -> CoreCommand.RevokeAllPcSessions(
                FfiConverterTypeSessionId.read(buf),
                )
            38 -> CoreCommand.Session(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeSessionAction.read(buf),
                )
            39 -> CoreCommand.DrainSessionEvents(
                FfiConverterTypeSessionId.read(buf),
                )
            40 -> CoreCommand.ListDirectoryRange(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeDirectoryRange.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: CoreCommand): ULong = when(value) {
        is CoreCommand.GetContractVersion -> {

            (
                4UL
            )
        }
        is CoreCommand.OpenTab -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.CloseTab -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
            )
        }
        is CoreCommand.ListDirectory -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.CreateFile -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.CreateDirectory -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.RenameEntry -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`fromPath`)
                + FfiConverterString.allocationSize(value.`toPath`)
            )
        }
        is CoreCommand.SetClipboard -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeClipboardMode.allocationSize(value.`mode`)
                + FfiConverterSequenceString.allocationSize(value.`paths`)
            )
        }
        is CoreCommand.ClearClipboard -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.CopyEntries -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceString.allocationSize(value.`sources`)
                + FfiConverterString.allocationSize(value.`destinationDir`)
                + FfiConverterOptionalTypeConflictResolution.allocationSize(value.`conflictResolution`)
            )
        }
        is CoreCommand.MoveEntries -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceString.allocationSize(value.`sources`)
                + FfiConverterString.allocationSize(value.`destinationDir`)
                + FfiConverterOptionalTypeConflictResolution.allocationSize(value.`conflictResolution`)
            )
        }
        is CoreCommand.PasteClipboard -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`destinationDir`)
                + FfiConverterOptionalTypeConflictResolution.allocationSize(value.`conflictResolution`)
            )
        }
        is CoreCommand.MoveToTrash -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceString.allocationSize(value.`paths`)
            )
        }
        is CoreCommand.ListTrash -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.RestoreFromTrash -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeTrashItemId.allocationSize(value.`itemIds`)
                + FfiConverterOptionalTypeConflictResolution.allocationSize(value.`conflictResolution`)
            )
        }
        is CoreCommand.DeleteTrashItemPermanently -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTrashItemId.allocationSize(value.`itemId`)
            )
        }
        is CoreCommand.EmptyTrash -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.ResolveConflict -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`conflictId`)
                + FfiConverterTypeConflictResolution.allocationSize(value.`resolution`)
            )
        }
        is CoreCommand.CancelConflict -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`conflictId`)
            )
        }
        is CoreCommand.InspectImage -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreCommand.LoadImagePreview -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypePreviewRequest.allocationSize(value.`request`)
            )
        }
        is CoreCommand.RotateImage -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypeRotationDirection.allocationSize(value.`direction`)
            )
        }
        is CoreCommand.OpenTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterOptionalULong.allocationSize(value.`maxEditableBytes`)
                + FfiConverterOptionalULong.allocationSize(value.`windowBytes`)
            )
        }
        is CoreCommand.ReadTextWindow -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterULong.allocationSize(value.`offsetBytes`)
                + FfiConverterOptionalULong.allocationSize(value.`maxBytes`)
            )
        }
        is CoreCommand.UpdateTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterString.allocationSize(value.`content`)
            )
        }
        is CoreCommand.UndoTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
            )
        }
        is CoreCommand.RedoTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
            )
        }
        is CoreCommand.SaveTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterTypeTextDocumentSaveMode.allocationSize(value.`mode`)
            )
        }
        is CoreCommand.CloseTextDocument -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
            )
        }
        is CoreCommand.UpdatePcAccessTransport -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypePcAccessTransportSettings.allocationSize(value.`settings`)
            )
        }
        is CoreCommand.ResetPcAccessTransport -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.IssuePcPairingCode -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.ApprovePcQrPairing -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`challengeId`)
                + FfiConverterString.allocationSize(value.`verificationNonce`)
                + FfiConverterOptionalString.allocationSize(value.`clientLabel`)
            )
        }
        is CoreCommand.RejectPcQrPairing -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`challengeId`)
            )
        }
        is CoreCommand.ListPcSessions -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.RevokePcSession -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeSessionId.allocationSize(value.`targetSessionId`)
            )
        }
        is CoreCommand.RevokeAllPcSessions -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.Session -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeSessionAction.allocationSize(value.`action`)
            )
        }
        is CoreCommand.DrainSessionEvents -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
            )
        }
        is CoreCommand.ListDirectoryRange -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypeDirectoryRange.allocationSize(value.`range`)
            )
        }
    }

    override fun write(value: CoreCommand, buf: ByteBuffer) {
        when(value) {
            is CoreCommand.GetContractVersion -> {
                buf.putInt(1)
                Unit
            }
            is CoreCommand.OpenTab -> {
                buf.putInt(2)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.CloseTab -> {
                buf.putInt(3)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                Unit
            }
            is CoreCommand.ListDirectory -> {
                buf.putInt(4)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.CreateFile -> {
                buf.putInt(5)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.CreateDirectory -> {
                buf.putInt(6)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.RenameEntry -> {
                buf.putInt(7)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`fromPath`, buf)
                FfiConverterString.write(value.`toPath`, buf)
                Unit
            }
            is CoreCommand.SetClipboard -> {
                buf.putInt(8)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeClipboardMode.write(value.`mode`, buf)
                FfiConverterSequenceString.write(value.`paths`, buf)
                Unit
            }
            is CoreCommand.ClearClipboard -> {
                buf.putInt(9)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.CopyEntries -> {
                buf.putInt(10)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceString.write(value.`sources`, buf)
                FfiConverterString.write(value.`destinationDir`, buf)
                FfiConverterOptionalTypeConflictResolution.write(value.`conflictResolution`, buf)
                Unit
            }
            is CoreCommand.MoveEntries -> {
                buf.putInt(11)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceString.write(value.`sources`, buf)
                FfiConverterString.write(value.`destinationDir`, buf)
                FfiConverterOptionalTypeConflictResolution.write(value.`conflictResolution`, buf)
                Unit
            }
            is CoreCommand.PasteClipboard -> {
                buf.putInt(12)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`destinationDir`, buf)
                FfiConverterOptionalTypeConflictResolution.write(value.`conflictResolution`, buf)
                Unit
            }
            is CoreCommand.MoveToTrash -> {
                buf.putInt(13)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceString.write(value.`paths`, buf)
                Unit
            }
            is CoreCommand.ListTrash -> {
                buf.putInt(14)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.RestoreFromTrash -> {
                buf.putInt(15)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeTrashItemId.write(value.`itemIds`, buf)
                FfiConverterOptionalTypeConflictResolution.write(value.`conflictResolution`, buf)
                Unit
            }
            is CoreCommand.DeleteTrashItemPermanently -> {
                buf.putInt(16)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTrashItemId.write(value.`itemId`, buf)
                Unit
            }
            is CoreCommand.EmptyTrash -> {
                buf.putInt(17)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.ResolveConflict -> {
                buf.putInt(18)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`conflictId`, buf)
                FfiConverterTypeConflictResolution.write(value.`resolution`, buf)
                Unit
            }
            is CoreCommand.CancelConflict -> {
                buf.putInt(19)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`conflictId`, buf)
                Unit
            }
            is CoreCommand.InspectImage -> {
                buf.putInt(20)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreCommand.LoadImagePreview -> {
                buf.putInt(21)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypePreviewRequest.write(value.`request`, buf)
                Unit
            }
            is CoreCommand.RotateImage -> {
                buf.putInt(22)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypeRotationDirection.write(value.`direction`, buf)
                Unit
            }
            is CoreCommand.OpenTextDocument -> {
                buf.putInt(23)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterOptionalULong.write(value.`maxEditableBytes`, buf)
                FfiConverterOptionalULong.write(value.`windowBytes`, buf)
                Unit
            }
            is CoreCommand.ReadTextWindow -> {
                buf.putInt(24)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterULong.write(value.`offsetBytes`, buf)
                FfiConverterOptionalULong.write(value.`maxBytes`, buf)
                Unit
            }
            is CoreCommand.UpdateTextDocument -> {
                buf.putInt(25)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterString.write(value.`content`, buf)
                Unit
            }
            is CoreCommand.UndoTextDocument -> {
                buf.putInt(26)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                Unit
            }
            is CoreCommand.RedoTextDocument -> {
                buf.putInt(27)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                Unit
            }
            is CoreCommand.SaveTextDocument -> {
                buf.putInt(28)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterTypeTextDocumentSaveMode.write(value.`mode`, buf)
                Unit
            }
            is CoreCommand.CloseTextDocument -> {
                buf.putInt(29)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                Unit
            }
            is CoreCommand.UpdatePcAccessTransport -> {
                buf.putInt(30)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypePcAccessTransportSettings.write(value.`settings`, buf)
                Unit
            }
            is CoreCommand.ResetPcAccessTransport -> {
                buf.putInt(31)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.IssuePcPairingCode -> {
                buf.putInt(32)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.ApprovePcQrPairing -> {
                buf.putInt(33)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`challengeId`, buf)
                FfiConverterString.write(value.`verificationNonce`, buf)
                FfiConverterOptionalString.write(value.`clientLabel`, buf)
                Unit
            }
            is CoreCommand.RejectPcQrPairing -> {
                buf.putInt(34)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`challengeId`, buf)
                Unit
            }
            is CoreCommand.ListPcSessions -> {
                buf.putInt(35)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.RevokePcSession -> {
                buf.putInt(36)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeSessionId.write(value.`targetSessionId`, buf)
                Unit
            }
            is CoreCommand.RevokeAllPcSessions -> {
                buf.putInt(37)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.Session -> {
                buf.putInt(38)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeSessionAction.write(value.`action`, buf)
                Unit
            }
            is CoreCommand.DrainSessionEvents -> {
                buf.putInt(39)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                Unit
            }
            is CoreCommand.ListDirectoryRange -> {
                buf.putInt(40)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypeDirectoryRange.write(value.`range`, buf)
                Unit
            }
        }.let {  }
    }
}

sealed class CoreEvent {

    data class ContractVersionReported(
        val `version`: com.zeex.core.uniffi.contracts.ContractVersion) : CoreEvent()

    {

        companion object
    }

    data class TabOpened(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `path`: kotlin.String) : CoreEvent()

    {

        companion object
    }

    data class TabClosed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId) : CoreEvent()

    {

        companion object
    }

    data class DirectoryListed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `path`: kotlin.String,
        val `entries`: List<com.zeex.core.uniffi.contracts.StorageEntryMetadata>) : CoreEvent()

    {

        companion object
    }

    data class EntryCreated(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `entry`: com.zeex.core.uniffi.contracts.StorageEntryMetadata) : CoreEvent()

    {

        companion object
    }

    data class EntryRenamed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `fromPath`: kotlin.String,
        val `entry`: com.zeex.core.uniffi.contracts.StorageEntryMetadata) : CoreEvent()

    {

        companion object
    }

    data class ClipboardUpdated(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `clipboard`: com.zeex.core.uniffi.contracts.SessionClipboard?) : CoreEvent()

    {

        companion object
    }

    data class TransferCompleted(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `operation`: com.zeex.core.uniffi.contracts.ConflictOperation,
        val `entries`: List<com.zeex.core.uniffi.contracts.TransferEntryOutcome>,
        val `appliedToAllPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?) : CoreEvent()

    {

        companion object
    }

    data class TrashItemsMoved(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `items`: List<com.zeex.core.uniffi.contracts.TrashItemMetadata>) : CoreEvent()

    {

        companion object
    }

    data class TrashListed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `items`: List<com.zeex.core.uniffi.contracts.TrashItemMetadata>) : CoreEvent()

    {

        companion object
    }

    data class TrashRestored(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `entries`: List<com.zeex.core.uniffi.contracts.RestoreEntryOutcome>,
        val `appliedToAllPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?) : CoreEvent()

    {

        companion object
    }

    data class TrashItemDeletedPermanently(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `itemId`: com.zeex.core.uniffi.contracts.TrashItemId) : CoreEvent()

    {

        companion object
    }

    data class TrashEmptied(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `removedCount`: kotlin.ULong) : CoreEvent()

    {

        companion object
    }

    data class ConflictRequired(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `conflictId`: kotlin.String,
        val `prompt`: com.zeex.core.uniffi.contracts.ConflictPrompt,
        val `completedCount`: kotlin.ULong,
        val `remainingItems`: kotlin.ULong) : CoreEvent()

    {

        companion object
    }

    data class ConflictCancelled(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `conflictId`: kotlin.String,
        val `operation`: com.zeex.core.uniffi.contracts.ConflictOperation,
        val `completedCount`: kotlin.ULong,
        val `cancelledItems`: kotlin.ULong) : CoreEvent()

    {

        companion object
    }

    data class ImageInspected(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `metadata`: com.zeex.core.uniffi.contracts.ImageMetadata) : CoreEvent()

    {

        companion object
    }

    data class ImagePreviewLoaded(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `relativePath`: kotlin.String,
        val `preview`: com.zeex.core.uniffi.contracts.ImagePreview,
        val `cacheHit`: kotlin.Boolean) : CoreEvent()

    {

        companion object
    }

    data class ImageRotated(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `report`: com.zeex.core.uniffi.contracts.ImageRotationReport) : CoreEvent()

    {

        companion object
    }

    data class TextDocumentOpened(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `outcome`: com.zeex.core.uniffi.contracts.OpenedTextDocument) : CoreEvent()

    {

        companion object
    }

    data class TextWindowRead(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `window`: com.zeex.core.uniffi.contracts.TextWindow) : CoreEvent()

    {

        companion object
    }

    data class TextDocumentUpdated(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String,
        val `snapshot`: com.zeex.core.uniffi.contracts.TextEditorSnapshot) : CoreEvent()

    {

        companion object
    }

    data class TextDocumentSaved(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String,
        val `report`: com.zeex.core.uniffi.contracts.TextSaveReport,
        val `snapshot`: com.zeex.core.uniffi.contracts.TextEditorSnapshot) : CoreEvent()

    {

        companion object
    }

    data class TextDocumentExternalConflict(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String,
        val `relativePath`: kotlin.String,
        val `expectedRevision`: com.zeex.core.uniffi.contracts.TextRevision,
        val `actualState`: com.zeex.core.uniffi.contracts.ConflictActualState) : CoreEvent()

    {

        companion object
    }

    data class TextDocumentClosed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `documentId`: kotlin.String) : CoreEvent()

    {

        companion object
    }

    data class PcAccessTransportUpdated(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `settings`: com.zeex.core.uniffi.contracts.PcAccessTransportSettings) : CoreEvent()

    {

        companion object
    }

    data class CommandFailed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId?,
        val `error`: com.zeex.core.uniffi.contracts.ZeexException) : CoreEvent()

    {

        companion object
    }

    data class PcPairingCodeIssued(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `pairingCode`: com.zeex.core.uniffi.contracts.PcPairingCodeSnapshot) : CoreEvent()

    {

        companion object
    }

    data class PcQrPairingApproved(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `challengeId`: kotlin.String,
        val `clientLabel`: kotlin.String,
        val `transportMode`: com.zeex.core.uniffi.contracts.TransportSecurityMode) : CoreEvent()

    {

        companion object
    }

    data class PcQrPairingRejected(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `challengeId`: kotlin.String) : CoreEvent()

    {

        companion object
    }

    data class PcSessionsListed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `sessions`: List<com.zeex.core.uniffi.contracts.PcSessionInfo>) : CoreEvent()

    {

        companion object
    }

    data class PcSessionRevoked(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `targetSessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `revoked`: kotlin.Boolean) : CoreEvent()

    {

        companion object
    }

    data class AllPcSessionsRevoked(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `revokedSessionIds`: List<com.zeex.core.uniffi.contracts.SessionId>) : CoreEvent()

    {

        companion object
    }

    data class SessionState(
        val `snapshot`: com.zeex.core.uniffi.contracts.SessionSnapshot) : CoreEvent()

    {

        companion object
    }

    data class BackHandled(
        val `snapshot`: com.zeex.core.uniffi.contracts.SessionSnapshot,
        val `outcome`: com.zeex.core.uniffi.contracts.BackActionOutcome) : CoreEvent()

    {

        companion object
    }

    data class NavigateUpHandled(
        val `snapshot`: com.zeex.core.uniffi.contracts.SessionSnapshot,
        val `outcome`: com.zeex.core.uniffi.contracts.NavigateUpOutcome) : CoreEvent()

    {

        companion object
    }

    data class SessionEvents(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `events`: List<com.zeex.core.uniffi.contracts.SessionEvent>) : CoreEvent()

    {

        companion object
    }

    data class DirectoryRangeListed(
        val `sessionId`: com.zeex.core.uniffi.contracts.SessionId,
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `path`: kotlin.String,
        val `page`: com.zeex.core.uniffi.contracts.DirectoryPage) : CoreEvent()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeCoreEvent : FfiConverterRustBuffer<CoreEvent>{
    override fun read(buf: ByteBuffer): CoreEvent {
        return when(buf.getInt()) {
            1 -> CoreEvent.ContractVersionReported(
                FfiConverterTypeContractVersion.read(buf),
                )
            2 -> CoreEvent.TabOpened(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> CoreEvent.TabClosed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                )
            4 -> CoreEvent.DirectoryListed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterSequenceTypeStorageEntryMetadata.read(buf),
                )
            5 -> CoreEvent.EntryCreated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeStorageEntryMetadata.read(buf),
                )
            6 -> CoreEvent.EntryRenamed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeStorageEntryMetadata.read(buf),
                )
            7 -> CoreEvent.ClipboardUpdated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterOptionalTypeSessionClipboard.read(buf),
                )
            8 -> CoreEvent.TransferCompleted(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeConflictOperation.read(buf),
                FfiConverterSequenceTypeTransferEntryOutcome.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                )
            9 -> CoreEvent.TrashItemsMoved(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeTrashItemMetadata.read(buf),
                )
            10 -> CoreEvent.TrashListed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeTrashItemMetadata.read(buf),
                )
            11 -> CoreEvent.TrashRestored(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeRestoreEntryOutcome.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                )
            12 -> CoreEvent.TrashItemDeletedPermanently(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTrashItemId.read(buf),
                )
            13 -> CoreEvent.TrashEmptied(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterULong.read(buf),
                )
            14 -> CoreEvent.ConflictRequired(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeConflictPrompt.read(buf),
                FfiConverterULong.read(buf),
                FfiConverterULong.read(buf),
                )
            15 -> CoreEvent.ConflictCancelled(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeConflictOperation.read(buf),
                FfiConverterULong.read(buf),
                FfiConverterULong.read(buf),
                )
            16 -> CoreEvent.ImageInspected(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeImageMetadata.read(buf),
                )
            17 -> CoreEvent.ImagePreviewLoaded(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeImagePreview.read(buf),
                FfiConverterBoolean.read(buf),
                )
            18 -> CoreEvent.ImageRotated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeImageRotationReport.read(buf),
                )
            19 -> CoreEvent.TextDocumentOpened(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeOpenedTextDocument.read(buf),
                )
            20 -> CoreEvent.TextWindowRead(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTextWindow.read(buf),
                )
            21 -> CoreEvent.TextDocumentUpdated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeTextEditorSnapshot.read(buf),
                )
            22 -> CoreEvent.TextDocumentSaved(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeTextSaveReport.read(buf),
                FfiConverterTypeTextEditorSnapshot.read(buf),
                )
            23 -> CoreEvent.TextDocumentExternalConflict(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeTextRevision.read(buf),
                FfiConverterTypeConflictActualState.read(buf),
                )
            24 -> CoreEvent.TextDocumentClosed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            25 -> CoreEvent.PcAccessTransportUpdated(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypePcAccessTransportSettings.read(buf),
                )
            26 -> CoreEvent.CommandFailed(
                FfiConverterOptionalTypeSessionId.read(buf),
                FfiConverterTypeZeexError.read(buf),
                )
            27 -> CoreEvent.PcPairingCodeIssued(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypePcPairingCodeSnapshot.read(buf),
                )
            28 -> CoreEvent.PcQrPairingApproved(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeTransportSecurityMode.read(buf),
                )
            29 -> CoreEvent.PcQrPairingRejected(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterString.read(buf),
                )
            30 -> CoreEvent.PcSessionsListed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypePcSessionInfo.read(buf),
                )
            31 -> CoreEvent.PcSessionRevoked(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeSessionId.read(buf),
                FfiConverterBoolean.read(buf),
                )
            32 -> CoreEvent.AllPcSessionsRevoked(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeSessionId.read(buf),
                )
            33 -> CoreEvent.SessionState(
                FfiConverterTypeSessionSnapshot.read(buf),
                )
            34 -> CoreEvent.BackHandled(
                FfiConverterTypeSessionSnapshot.read(buf),
                FfiConverterTypeBackActionOutcome.read(buf),
                )
            35 -> CoreEvent.NavigateUpHandled(
                FfiConverterTypeSessionSnapshot.read(buf),
                FfiConverterTypeNavigateUpOutcome.read(buf),
                )
            36 -> CoreEvent.SessionEvents(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterSequenceTypeSessionEvent.read(buf),
                )
            37 -> CoreEvent.DirectoryRangeListed(
                FfiConverterTypeSessionId.read(buf),
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterTypeDirectoryPage.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: CoreEvent): ULong = when(value) {
        is CoreEvent.ContractVersionReported -> {

            (
                4UL
                + FfiConverterTypeContractVersion.allocationSize(value.`version`)
            )
        }
        is CoreEvent.TabOpened -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is CoreEvent.TabClosed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
            )
        }
        is CoreEvent.DirectoryListed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterSequenceTypeStorageEntryMetadata.allocationSize(value.`entries`)
            )
        }
        is CoreEvent.EntryCreated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeStorageEntryMetadata.allocationSize(value.`entry`)
            )
        }
        is CoreEvent.EntryRenamed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`fromPath`)
                + FfiConverterTypeStorageEntryMetadata.allocationSize(value.`entry`)
            )
        }
        is CoreEvent.ClipboardUpdated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterOptionalTypeSessionClipboard.allocationSize(value.`clipboard`)
            )
        }
        is CoreEvent.TransferCompleted -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeConflictOperation.allocationSize(value.`operation`)
                + FfiConverterSequenceTypeTransferEntryOutcome.allocationSize(value.`entries`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedToAllPolicy`)
            )
        }
        is CoreEvent.TrashItemsMoved -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeTrashItemMetadata.allocationSize(value.`items`)
            )
        }
        is CoreEvent.TrashListed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeTrashItemMetadata.allocationSize(value.`items`)
            )
        }
        is CoreEvent.TrashRestored -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeRestoreEntryOutcome.allocationSize(value.`entries`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedToAllPolicy`)
            )
        }
        is CoreEvent.TrashItemDeletedPermanently -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTrashItemId.allocationSize(value.`itemId`)
            )
        }
        is CoreEvent.TrashEmptied -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterULong.allocationSize(value.`removedCount`)
            )
        }
        is CoreEvent.ConflictRequired -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`conflictId`)
                + FfiConverterTypeConflictPrompt.allocationSize(value.`prompt`)
                + FfiConverterULong.allocationSize(value.`completedCount`)
                + FfiConverterULong.allocationSize(value.`remainingItems`)
            )
        }
        is CoreEvent.ConflictCancelled -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`conflictId`)
                + FfiConverterTypeConflictOperation.allocationSize(value.`operation`)
                + FfiConverterULong.allocationSize(value.`completedCount`)
                + FfiConverterULong.allocationSize(value.`cancelledItems`)
            )
        }
        is CoreEvent.ImageInspected -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeImageMetadata.allocationSize(value.`metadata`)
            )
        }
        is CoreEvent.ImagePreviewLoaded -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`relativePath`)
                + FfiConverterTypeImagePreview.allocationSize(value.`preview`)
                + FfiConverterBoolean.allocationSize(value.`cacheHit`)
            )
        }
        is CoreEvent.ImageRotated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeImageRotationReport.allocationSize(value.`report`)
            )
        }
        is CoreEvent.TextDocumentOpened -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeOpenedTextDocument.allocationSize(value.`outcome`)
            )
        }
        is CoreEvent.TextWindowRead -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTextWindow.allocationSize(value.`window`)
            )
        }
        is CoreEvent.TextDocumentUpdated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterTypeTextEditorSnapshot.allocationSize(value.`snapshot`)
            )
        }
        is CoreEvent.TextDocumentSaved -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterTypeTextSaveReport.allocationSize(value.`report`)
                + FfiConverterTypeTextEditorSnapshot.allocationSize(value.`snapshot`)
            )
        }
        is CoreEvent.TextDocumentExternalConflict -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterString.allocationSize(value.`relativePath`)
                + FfiConverterTypeTextRevision.allocationSize(value.`expectedRevision`)
                + FfiConverterTypeConflictActualState.allocationSize(value.`actualState`)
            )
        }
        is CoreEvent.TextDocumentClosed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`documentId`)
            )
        }
        is CoreEvent.PcAccessTransportUpdated -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypePcAccessTransportSettings.allocationSize(value.`settings`)
            )
        }
        is CoreEvent.CommandFailed -> {

            (
                4UL
                + FfiConverterOptionalTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeZeexError.allocationSize(value.`error`)
            )
        }
        is CoreEvent.PcPairingCodeIssued -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypePcPairingCodeSnapshot.allocationSize(value.`pairingCode`)
            )
        }
        is CoreEvent.PcQrPairingApproved -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`challengeId`)
                + FfiConverterString.allocationSize(value.`clientLabel`)
                + FfiConverterTypeTransportSecurityMode.allocationSize(value.`transportMode`)
            )
        }
        is CoreEvent.PcQrPairingRejected -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterString.allocationSize(value.`challengeId`)
            )
        }
        is CoreEvent.PcSessionsListed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypePcSessionInfo.allocationSize(value.`sessions`)
            )
        }
        is CoreEvent.PcSessionRevoked -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeSessionId.allocationSize(value.`targetSessionId`)
                + FfiConverterBoolean.allocationSize(value.`revoked`)
            )
        }
        is CoreEvent.AllPcSessionsRevoked -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeSessionId.allocationSize(value.`revokedSessionIds`)
            )
        }
        is CoreEvent.SessionState -> {

            (
                4UL
                + FfiConverterTypeSessionSnapshot.allocationSize(value.`snapshot`)
            )
        }
        is CoreEvent.BackHandled -> {

            (
                4UL
                + FfiConverterTypeSessionSnapshot.allocationSize(value.`snapshot`)
                + FfiConverterTypeBackActionOutcome.allocationSize(value.`outcome`)
            )
        }
        is CoreEvent.NavigateUpHandled -> {

            (
                4UL
                + FfiConverterTypeSessionSnapshot.allocationSize(value.`snapshot`)
                + FfiConverterTypeNavigateUpOutcome.allocationSize(value.`outcome`)
            )
        }
        is CoreEvent.SessionEvents -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterSequenceTypeSessionEvent.allocationSize(value.`events`)
            )
        }
        is CoreEvent.DirectoryRangeListed -> {

            (
                4UL
                + FfiConverterTypeSessionId.allocationSize(value.`sessionId`)
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypeDirectoryPage.allocationSize(value.`page`)
            )
        }
    }

    override fun write(value: CoreEvent, buf: ByteBuffer) {
        when(value) {
            is CoreEvent.ContractVersionReported -> {
                buf.putInt(1)
                FfiConverterTypeContractVersion.write(value.`version`, buf)
                Unit
            }
            is CoreEvent.TabOpened -> {
                buf.putInt(2)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is CoreEvent.TabClosed -> {
                buf.putInt(3)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                Unit
            }
            is CoreEvent.DirectoryListed -> {
                buf.putInt(4)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterSequenceTypeStorageEntryMetadata.write(value.`entries`, buf)
                Unit
            }
            is CoreEvent.EntryCreated -> {
                buf.putInt(5)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeStorageEntryMetadata.write(value.`entry`, buf)
                Unit
            }
            is CoreEvent.EntryRenamed -> {
                buf.putInt(6)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`fromPath`, buf)
                FfiConverterTypeStorageEntryMetadata.write(value.`entry`, buf)
                Unit
            }
            is CoreEvent.ClipboardUpdated -> {
                buf.putInt(7)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterOptionalTypeSessionClipboard.write(value.`clipboard`, buf)
                Unit
            }
            is CoreEvent.TransferCompleted -> {
                buf.putInt(8)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeConflictOperation.write(value.`operation`, buf)
                FfiConverterSequenceTypeTransferEntryOutcome.write(value.`entries`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedToAllPolicy`, buf)
                Unit
            }
            is CoreEvent.TrashItemsMoved -> {
                buf.putInt(9)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeTrashItemMetadata.write(value.`items`, buf)
                Unit
            }
            is CoreEvent.TrashListed -> {
                buf.putInt(10)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeTrashItemMetadata.write(value.`items`, buf)
                Unit
            }
            is CoreEvent.TrashRestored -> {
                buf.putInt(11)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeRestoreEntryOutcome.write(value.`entries`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedToAllPolicy`, buf)
                Unit
            }
            is CoreEvent.TrashItemDeletedPermanently -> {
                buf.putInt(12)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTrashItemId.write(value.`itemId`, buf)
                Unit
            }
            is CoreEvent.TrashEmptied -> {
                buf.putInt(13)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterULong.write(value.`removedCount`, buf)
                Unit
            }
            is CoreEvent.ConflictRequired -> {
                buf.putInt(14)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`conflictId`, buf)
                FfiConverterTypeConflictPrompt.write(value.`prompt`, buf)
                FfiConverterULong.write(value.`completedCount`, buf)
                FfiConverterULong.write(value.`remainingItems`, buf)
                Unit
            }
            is CoreEvent.ConflictCancelled -> {
                buf.putInt(15)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`conflictId`, buf)
                FfiConverterTypeConflictOperation.write(value.`operation`, buf)
                FfiConverterULong.write(value.`completedCount`, buf)
                FfiConverterULong.write(value.`cancelledItems`, buf)
                Unit
            }
            is CoreEvent.ImageInspected -> {
                buf.putInt(16)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeImageMetadata.write(value.`metadata`, buf)
                Unit
            }
            is CoreEvent.ImagePreviewLoaded -> {
                buf.putInt(17)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`relativePath`, buf)
                FfiConverterTypeImagePreview.write(value.`preview`, buf)
                FfiConverterBoolean.write(value.`cacheHit`, buf)
                Unit
            }
            is CoreEvent.ImageRotated -> {
                buf.putInt(18)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeImageRotationReport.write(value.`report`, buf)
                Unit
            }
            is CoreEvent.TextDocumentOpened -> {
                buf.putInt(19)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeOpenedTextDocument.write(value.`outcome`, buf)
                Unit
            }
            is CoreEvent.TextWindowRead -> {
                buf.putInt(20)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTextWindow.write(value.`window`, buf)
                Unit
            }
            is CoreEvent.TextDocumentUpdated -> {
                buf.putInt(21)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterTypeTextEditorSnapshot.write(value.`snapshot`, buf)
                Unit
            }
            is CoreEvent.TextDocumentSaved -> {
                buf.putInt(22)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterTypeTextSaveReport.write(value.`report`, buf)
                FfiConverterTypeTextEditorSnapshot.write(value.`snapshot`, buf)
                Unit
            }
            is CoreEvent.TextDocumentExternalConflict -> {
                buf.putInt(23)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterString.write(value.`relativePath`, buf)
                FfiConverterTypeTextRevision.write(value.`expectedRevision`, buf)
                FfiConverterTypeConflictActualState.write(value.`actualState`, buf)
                Unit
            }
            is CoreEvent.TextDocumentClosed -> {
                buf.putInt(24)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`documentId`, buf)
                Unit
            }
            is CoreEvent.PcAccessTransportUpdated -> {
                buf.putInt(25)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypePcAccessTransportSettings.write(value.`settings`, buf)
                Unit
            }
            is CoreEvent.CommandFailed -> {
                buf.putInt(26)
                FfiConverterOptionalTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeZeexError.write(value.`error`, buf)
                Unit
            }
            is CoreEvent.PcPairingCodeIssued -> {
                buf.putInt(27)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypePcPairingCodeSnapshot.write(value.`pairingCode`, buf)
                Unit
            }
            is CoreEvent.PcQrPairingApproved -> {
                buf.putInt(28)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`challengeId`, buf)
                FfiConverterString.write(value.`clientLabel`, buf)
                FfiConverterTypeTransportSecurityMode.write(value.`transportMode`, buf)
                Unit
            }
            is CoreEvent.PcQrPairingRejected -> {
                buf.putInt(29)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterString.write(value.`challengeId`, buf)
                Unit
            }
            is CoreEvent.PcSessionsListed -> {
                buf.putInt(30)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypePcSessionInfo.write(value.`sessions`, buf)
                Unit
            }
            is CoreEvent.PcSessionRevoked -> {
                buf.putInt(31)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeSessionId.write(value.`targetSessionId`, buf)
                FfiConverterBoolean.write(value.`revoked`, buf)
                Unit
            }
            is CoreEvent.AllPcSessionsRevoked -> {
                buf.putInt(32)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeSessionId.write(value.`revokedSessionIds`, buf)
                Unit
            }
            is CoreEvent.SessionState -> {
                buf.putInt(33)
                FfiConverterTypeSessionSnapshot.write(value.`snapshot`, buf)
                Unit
            }
            is CoreEvent.BackHandled -> {
                buf.putInt(34)
                FfiConverterTypeSessionSnapshot.write(value.`snapshot`, buf)
                FfiConverterTypeBackActionOutcome.write(value.`outcome`, buf)
                Unit
            }
            is CoreEvent.NavigateUpHandled -> {
                buf.putInt(35)
                FfiConverterTypeSessionSnapshot.write(value.`snapshot`, buf)
                FfiConverterTypeNavigateUpOutcome.write(value.`outcome`, buf)
                Unit
            }
            is CoreEvent.SessionEvents -> {
                buf.putInt(36)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterSequenceTypeSessionEvent.write(value.`events`, buf)
                Unit
            }
            is CoreEvent.DirectoryRangeListed -> {
                buf.putInt(37)
                FfiConverterTypeSessionId.write(value.`sessionId`, buf)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypeDirectoryPage.write(value.`page`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class ExifOrientation {

    NORMAL,
    FLIP_HORIZONTAL,
    ROTATE180,
    FLIP_VERTICAL,
    TRANSPOSE,
    ROTATE90_CW,
    TRANSVERSE,
    ROTATE270_CW;

    companion object
}

public object FfiConverterTypeExifOrientation: FfiConverterRustBuffer<ExifOrientation> {
    override fun read(buf: ByteBuffer) = try {
        ExifOrientation.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ExifOrientation) = 4UL

    override fun write(value: ExifOrientation, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class FolderContextAction {

    CREATE_FILE,
    CREATE_DIRECTORY,
    PASTE,
    CANCEL_CLIPBOARD;

    companion object
}

public object FfiConverterTypeFolderContextAction: FfiConverterRustBuffer<FolderContextAction> {
    override fun read(buf: ByteBuffer) = try {
        FolderContextAction.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: FolderContextAction) = 4UL

    override fun write(value: FolderContextAction, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class FsChangeKind {

    CREATED,
    MODIFIED,
    RENAMED,
    COPIED,
    MOVED,
    MOVED_TO_TRASH,
    RESTORED_FROM_TRASH;

    companion object
}

public object FfiConverterTypeFsChangeKind: FfiConverterRustBuffer<FsChangeKind> {
    override fun read(buf: ByteBuffer) = try {
        FsChangeKind.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: FsChangeKind) = 4UL

    override fun write(value: FsChangeKind, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class ImageFormat {

    PNG,
    JPEG;

    companion object
}

public object FfiConverterTypeImageFormat: FfiConverterRustBuffer<ImageFormat> {
    override fun read(buf: ByteBuffer) = try {
        ImageFormat.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: ImageFormat) = 4UL

    override fun write(value: ImageFormat, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class JpegRotationMode {

    LOSSLESS_DCT,
    LOSSLESS_EXIF_ORIENTATION;

    companion object
}

public object FfiConverterTypeJpegRotationMode: FfiConverterRustBuffer<JpegRotationMode> {
    override fun read(buf: ByteBuffer) = try {
        JpegRotationMode.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: JpegRotationMode) = 4UL

    override fun write(value: JpegRotationMode, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class LineEndingStyle {

    LF,
    CRLF,
    NONE;

    companion object
}

public object FfiConverterTypeLineEndingStyle: FfiConverterRustBuffer<LineEndingStyle> {
    override fun read(buf: ByteBuffer) = try {
        LineEndingStyle.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: LineEndingStyle) = 4UL

    override fun write(value: LineEndingStyle, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class NavigateUpOutcome {

    data class Navigated(
        val `path`: kotlin.String) : NavigateUpOutcome()

    {

        companion object
    }

    object AtRoot : NavigateUpOutcome()

    companion object
}

public object FfiConverterTypeNavigateUpOutcome : FfiConverterRustBuffer<NavigateUpOutcome>{
    override fun read(buf: ByteBuffer): NavigateUpOutcome {
        return when(buf.getInt()) {
            1 -> NavigateUpOutcome.Navigated(
                FfiConverterString.read(buf),
                )
            2 -> NavigateUpOutcome.AtRoot
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: NavigateUpOutcome): ULong = when(value) {
        is NavigateUpOutcome.Navigated -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is NavigateUpOutcome.AtRoot -> {

            (
                4UL
            )
        }
    }

    override fun write(value: NavigateUpOutcome, buf: ByteBuffer) {
        when(value) {
            is NavigateUpOutcome.Navigated -> {
                buf.putInt(1)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is NavigateUpOutcome.AtRoot -> {
                buf.putInt(2)
                Unit
            }
        }.let {  }
    }
}

sealed class OpenedTextDocument {

    data class Editable(
        val `documentId`: kotlin.String,
        val `snapshot`: com.zeex.core.uniffi.contracts.TextEditorSnapshot) : OpenedTextDocument()

    {

        companion object
    }

    data class ReadOnlyTooLarge(
        val `document`: com.zeex.core.uniffi.contracts.ReadOnlyTextDocument,
        val `initialWindow`: com.zeex.core.uniffi.contracts.TextWindow) : OpenedTextDocument()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeOpenedTextDocument : FfiConverterRustBuffer<OpenedTextDocument>{
    override fun read(buf: ByteBuffer): OpenedTextDocument {
        return when(buf.getInt()) {
            1 -> OpenedTextDocument.Editable(
                FfiConverterString.read(buf),
                FfiConverterTypeTextEditorSnapshot.read(buf),
                )
            2 -> OpenedTextDocument.ReadOnlyTooLarge(
                FfiConverterTypeReadOnlyTextDocument.read(buf),
                FfiConverterTypeTextWindow.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: OpenedTextDocument): ULong = when(value) {
        is OpenedTextDocument.Editable -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`documentId`)
                + FfiConverterTypeTextEditorSnapshot.allocationSize(value.`snapshot`)
            )
        }
        is OpenedTextDocument.ReadOnlyTooLarge -> {

            (
                4UL
                + FfiConverterTypeReadOnlyTextDocument.allocationSize(value.`document`)
                + FfiConverterTypeTextWindow.allocationSize(value.`initialWindow`)
            )
        }
    }

    override fun write(value: OpenedTextDocument, buf: ByteBuffer) {
        when(value) {
            is OpenedTextDocument.Editable -> {
                buf.putInt(1)
                FfiConverterString.write(value.`documentId`, buf)
                FfiConverterTypeTextEditorSnapshot.write(value.`snapshot`, buf)
                Unit
            }
            is OpenedTextDocument.ReadOnlyTooLarge -> {
                buf.putInt(2)
                FfiConverterTypeReadOnlyTextDocument.write(value.`document`, buf)
                FfiConverterTypeTextWindow.write(value.`initialWindow`, buf)
                Unit
            }
        }.let {  }
    }
}

sealed class RestoreEntryOutcome {

    data class Restored(
        val `item`: com.zeex.core.uniffi.contracts.TrashItemMetadata,
        val `restoredRelativePath`: kotlin.String,
        val `appliedPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?,
        val `overwrittenTrashItemId`: com.zeex.core.uniffi.contracts.TrashItemId?) : RestoreEntryOutcome()

    {

        companion object
    }

    data class Skipped(
        val `item`: com.zeex.core.uniffi.contracts.TrashItemMetadata,
        val `existingRelativePath`: kotlin.String) : RestoreEntryOutcome()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeRestoreEntryOutcome : FfiConverterRustBuffer<RestoreEntryOutcome>{
    override fun read(buf: ByteBuffer): RestoreEntryOutcome {
        return when(buf.getInt()) {
            1 -> RestoreEntryOutcome.Restored(
                FfiConverterTypeTrashItemMetadata.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                FfiConverterOptionalTypeTrashItemId.read(buf),
                )
            2 -> RestoreEntryOutcome.Skipped(
                FfiConverterTypeTrashItemMetadata.read(buf),
                FfiConverterString.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: RestoreEntryOutcome): ULong = when(value) {
        is RestoreEntryOutcome.Restored -> {

            (
                4UL
                + FfiConverterTypeTrashItemMetadata.allocationSize(value.`item`)
                + FfiConverterString.allocationSize(value.`restoredRelativePath`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedPolicy`)
                + FfiConverterOptionalTypeTrashItemId.allocationSize(value.`overwrittenTrashItemId`)
            )
        }
        is RestoreEntryOutcome.Skipped -> {

            (
                4UL
                + FfiConverterTypeTrashItemMetadata.allocationSize(value.`item`)
                + FfiConverterString.allocationSize(value.`existingRelativePath`)
            )
        }
    }

    override fun write(value: RestoreEntryOutcome, buf: ByteBuffer) {
        when(value) {
            is RestoreEntryOutcome.Restored -> {
                buf.putInt(1)
                FfiConverterTypeTrashItemMetadata.write(value.`item`, buf)
                FfiConverterString.write(value.`restoredRelativePath`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedPolicy`, buf)
                FfiConverterOptionalTypeTrashItemId.write(value.`overwrittenTrashItemId`, buf)
                Unit
            }
            is RestoreEntryOutcome.Skipped -> {
                buf.putInt(2)
                FfiConverterTypeTrashItemMetadata.write(value.`item`, buf)
                FfiConverterString.write(value.`existingRelativePath`, buf)
                Unit
            }
        }.let {  }
    }
}

sealed class RestoreOutcome {

    data class Restored(
        val `item`: com.zeex.core.uniffi.contracts.TrashItemMetadata,
        val `restoredRelativePath`: kotlin.String,
        val `appliedPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?,
        val `overwrittenTrashItemId`: com.zeex.core.uniffi.contracts.TrashItemId?) : RestoreOutcome()

    {

        companion object
    }

    data class Skipped(
        val `item`: com.zeex.core.uniffi.contracts.TrashItemMetadata,
        val `existingRelativePath`: kotlin.String) : RestoreOutcome()

    {

        companion object
    }

    data class Conflict(
        val `prompt`: com.zeex.core.uniffi.contracts.ConflictPrompt) : RestoreOutcome()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeRestoreOutcome : FfiConverterRustBuffer<RestoreOutcome>{
    override fun read(buf: ByteBuffer): RestoreOutcome {
        return when(buf.getInt()) {
            1 -> RestoreOutcome.Restored(
                FfiConverterTypeTrashItemMetadata.read(buf),
                FfiConverterString.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                FfiConverterOptionalTypeTrashItemId.read(buf),
                )
            2 -> RestoreOutcome.Skipped(
                FfiConverterTypeTrashItemMetadata.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> RestoreOutcome.Conflict(
                FfiConverterTypeConflictPrompt.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: RestoreOutcome): ULong = when(value) {
        is RestoreOutcome.Restored -> {

            (
                4UL
                + FfiConverterTypeTrashItemMetadata.allocationSize(value.`item`)
                + FfiConverterString.allocationSize(value.`restoredRelativePath`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedPolicy`)
                + FfiConverterOptionalTypeTrashItemId.allocationSize(value.`overwrittenTrashItemId`)
            )
        }
        is RestoreOutcome.Skipped -> {

            (
                4UL
                + FfiConverterTypeTrashItemMetadata.allocationSize(value.`item`)
                + FfiConverterString.allocationSize(value.`existingRelativePath`)
            )
        }
        is RestoreOutcome.Conflict -> {

            (
                4UL
                + FfiConverterTypeConflictPrompt.allocationSize(value.`prompt`)
            )
        }
    }

    override fun write(value: RestoreOutcome, buf: ByteBuffer) {
        when(value) {
            is RestoreOutcome.Restored -> {
                buf.putInt(1)
                FfiConverterTypeTrashItemMetadata.write(value.`item`, buf)
                FfiConverterString.write(value.`restoredRelativePath`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedPolicy`, buf)
                FfiConverterOptionalTypeTrashItemId.write(value.`overwrittenTrashItemId`, buf)
                Unit
            }
            is RestoreOutcome.Skipped -> {
                buf.putInt(2)
                FfiConverterTypeTrashItemMetadata.write(value.`item`, buf)
                FfiConverterString.write(value.`existingRelativePath`, buf)
                Unit
            }
            is RestoreOutcome.Conflict -> {
                buf.putInt(3)
                FfiConverterTypeConflictPrompt.write(value.`prompt`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class RotationDirection {

    LEFT90,
    RIGHT90;

    companion object
}

public object FfiConverterTypeRotationDirection: FfiConverterRustBuffer<RotationDirection> {
    override fun read(buf: ByteBuffer) = try {
        RotationDirection.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: RotationDirection) = 4UL

    override fun write(value: RotationDirection, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class SelectionContextAction {

    OPEN,
    COPY,
    CUT,
    RENAME,
    DELETE,
    EDIT_TEXT,
    EDIT_IMAGE;

    companion object
}

public object FfiConverterTypeSelectionContextAction: FfiConverterRustBuffer<SelectionContextAction> {
    override fun read(buf: ByteBuffer) = try {
        SelectionContextAction.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: SelectionContextAction) = 4UL

    override fun write(value: SelectionContextAction, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class SessionAction {

    object GetSnapshot : SessionAction()

    data class SwitchTab(
        val `tabId`: com.zeex.core.uniffi.contracts.TabId) : SessionAction()

    {

        companion object
    }

    object SwitchNextTab : SessionAction()

    object SwitchPreviousTab : SessionAction()

    object ReopenLastClosedTab : SessionAction()

    data class NavigateTo(
        val `path`: kotlin.String) : SessionAction()

    {

        companion object
    }

    data class NavigateToBreadcrumb(
        val `index`: kotlin.UInt) : SessionAction()

    {

        companion object
    }

    object NavigateUp : SessionAction()

    object Back : SessionAction()

    data class ToggleSelection(
        val `path`: kotlin.String) : SessionAction()

    {

        companion object
    }

    data class SelectOnly(
        val `path`: kotlin.String) : SessionAction()

    {

        companion object
    }

    data class SelectMany(
        val `paths`: List<kotlin.String>) : SessionAction()

    {

        companion object
    }

    object SelectAll : SessionAction()

    object ClearSelection : SessionAction()

    object CopySelected : SessionAction()

    object CutSelected : SessionAction()

    companion object
}

public object FfiConverterTypeSessionAction : FfiConverterRustBuffer<SessionAction>{
    override fun read(buf: ByteBuffer): SessionAction {
        return when(buf.getInt()) {
            1 -> SessionAction.GetSnapshot
            2 -> SessionAction.SwitchTab(
                FfiConverterTypeTabId.read(buf),
                )
            3 -> SessionAction.SwitchNextTab
            4 -> SessionAction.SwitchPreviousTab
            5 -> SessionAction.ReopenLastClosedTab
            6 -> SessionAction.NavigateTo(
                FfiConverterString.read(buf),
                )
            7 -> SessionAction.NavigateToBreadcrumb(
                FfiConverterUInt.read(buf),
                )
            8 -> SessionAction.NavigateUp
            9 -> SessionAction.Back
            10 -> SessionAction.ToggleSelection(
                FfiConverterString.read(buf),
                )
            11 -> SessionAction.SelectOnly(
                FfiConverterString.read(buf),
                )
            12 -> SessionAction.SelectMany(
                FfiConverterSequenceString.read(buf),
                )
            13 -> SessionAction.SelectAll
            14 -> SessionAction.ClearSelection
            15 -> SessionAction.CopySelected
            16 -> SessionAction.CutSelected
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: SessionAction): ULong = when(value) {
        is SessionAction.GetSnapshot -> {

            (
                4UL
            )
        }
        is SessionAction.SwitchTab -> {

            (
                4UL
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
            )
        }
        is SessionAction.SwitchNextTab -> {

            (
                4UL
            )
        }
        is SessionAction.SwitchPreviousTab -> {

            (
                4UL
            )
        }
        is SessionAction.ReopenLastClosedTab -> {

            (
                4UL
            )
        }
        is SessionAction.NavigateTo -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is SessionAction.NavigateToBreadcrumb -> {

            (
                4UL
                + FfiConverterUInt.allocationSize(value.`index`)
            )
        }
        is SessionAction.NavigateUp -> {

            (
                4UL
            )
        }
        is SessionAction.Back -> {

            (
                4UL
            )
        }
        is SessionAction.ToggleSelection -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is SessionAction.SelectOnly -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
        }
        is SessionAction.SelectMany -> {

            (
                4UL
                + FfiConverterSequenceString.allocationSize(value.`paths`)
            )
        }
        is SessionAction.SelectAll -> {

            (
                4UL
            )
        }
        is SessionAction.ClearSelection -> {

            (
                4UL
            )
        }
        is SessionAction.CopySelected -> {

            (
                4UL
            )
        }
        is SessionAction.CutSelected -> {

            (
                4UL
            )
        }
    }

    override fun write(value: SessionAction, buf: ByteBuffer) {
        when(value) {
            is SessionAction.GetSnapshot -> {
                buf.putInt(1)
                Unit
            }
            is SessionAction.SwitchTab -> {
                buf.putInt(2)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                Unit
            }
            is SessionAction.SwitchNextTab -> {
                buf.putInt(3)
                Unit
            }
            is SessionAction.SwitchPreviousTab -> {
                buf.putInt(4)
                Unit
            }
            is SessionAction.ReopenLastClosedTab -> {
                buf.putInt(5)
                Unit
            }
            is SessionAction.NavigateTo -> {
                buf.putInt(6)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is SessionAction.NavigateToBreadcrumb -> {
                buf.putInt(7)
                FfiConverterUInt.write(value.`index`, buf)
                Unit
            }
            is SessionAction.NavigateUp -> {
                buf.putInt(8)
                Unit
            }
            is SessionAction.Back -> {
                buf.putInt(9)
                Unit
            }
            is SessionAction.ToggleSelection -> {
                buf.putInt(10)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is SessionAction.SelectOnly -> {
                buf.putInt(11)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is SessionAction.SelectMany -> {
                buf.putInt(12)
                FfiConverterSequenceString.write(value.`paths`, buf)
                Unit
            }
            is SessionAction.SelectAll -> {
                buf.putInt(13)
                Unit
            }
            is SessionAction.ClearSelection -> {
                buf.putInt(14)
                Unit
            }
            is SessionAction.CopySelected -> {
                buf.putInt(15)
                Unit
            }
            is SessionAction.CutSelected -> {
                buf.putInt(16)
                Unit
            }
        }.let {  }
    }
}

sealed class SessionEvent {

    data class FsChanged(
        val v1: com.zeex.core.uniffi.contracts.FsChangeEvent) : SessionEvent()

    {

        companion object
    }

    data class TabPathHealed(
        val `tabId`: com.zeex.core.uniffi.contracts.TabId,
        val `previousPath`: kotlin.String,
        val `currentPath`: kotlin.String) : SessionEvent()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeSessionEvent : FfiConverterRustBuffer<SessionEvent>{
    override fun read(buf: ByteBuffer): SessionEvent {
        return when(buf.getInt()) {
            1 -> SessionEvent.FsChanged(
                FfiConverterTypeFsChangeEvent.read(buf),
                )
            2 -> SessionEvent.TabPathHealed(
                FfiConverterTypeTabId.read(buf),
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: SessionEvent): ULong = when(value) {
        is SessionEvent.FsChanged -> {

            (
                4UL
                + FfiConverterTypeFsChangeEvent.allocationSize(value.v1)
            )
        }
        is SessionEvent.TabPathHealed -> {

            (
                4UL
                + FfiConverterTypeTabId.allocationSize(value.`tabId`)
                + FfiConverterString.allocationSize(value.`previousPath`)
                + FfiConverterString.allocationSize(value.`currentPath`)
            )
        }
    }

    override fun write(value: SessionEvent, buf: ByteBuffer) {
        when(value) {
            is SessionEvent.FsChanged -> {
                buf.putInt(1)
                FfiConverterTypeFsChangeEvent.write(value.v1, buf)
                Unit
            }
            is SessionEvent.TabPathHealed -> {
                buf.putInt(2)
                FfiConverterTypeTabId.write(value.`tabId`, buf)
                FfiConverterString.write(value.`previousPath`, buf)
                FfiConverterString.write(value.`currentPath`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class StorageEntryKind {

    FILE,
    DIRECTORY,
    SYMLINK;

    companion object
}

public object FfiConverterTypeStorageEntryKind: FfiConverterRustBuffer<StorageEntryKind> {
    override fun read(buf: ByteBuffer) = try {
        StorageEntryKind.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: StorageEntryKind) = 4UL

    override fun write(value: StorageEntryKind, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class TextDocumentSaveMode {

    STRICT_REVISION,
    FORCE_OVERWRITE;

    companion object
}

public object FfiConverterTypeTextDocumentSaveMode: FfiConverterRustBuffer<TextDocumentSaveMode> {
    override fun read(buf: ByteBuffer) = try {
        TextDocumentSaveMode.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: TextDocumentSaveMode) = 4UL

    override fun write(value: TextDocumentSaveMode, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class TransferEntryOutcome {

    data class Copied(
        val `report`: com.zeex.core.uniffi.contracts.CopyReport,
        val `appliedPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?,
        val `overwrittenTrashItemId`: com.zeex.core.uniffi.contracts.TrashItemId?) : TransferEntryOutcome()

    {

        companion object
    }

    data class Moved(
        val `report`: com.zeex.core.uniffi.contracts.MoveReport,
        val `appliedPolicy`: com.zeex.core.uniffi.contracts.ConflictPolicy?,
        val `overwrittenTrashItemId`: com.zeex.core.uniffi.contracts.TrashItemId?) : TransferEntryOutcome()

    {

        companion object
    }

    data class Skipped(
        val `sourceRelativePath`: kotlin.String,
        val `destinationRelativePath`: kotlin.String) : TransferEntryOutcome()

    {

        companion object
    }

    companion object
}

public object FfiConverterTypeTransferEntryOutcome : FfiConverterRustBuffer<TransferEntryOutcome>{
    override fun read(buf: ByteBuffer): TransferEntryOutcome {
        return when(buf.getInt()) {
            1 -> TransferEntryOutcome.Copied(
                FfiConverterTypeCopyReport.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                FfiConverterOptionalTypeTrashItemId.read(buf),
                )
            2 -> TransferEntryOutcome.Moved(
                FfiConverterTypeMoveReport.read(buf),
                FfiConverterOptionalTypeConflictPolicy.read(buf),
                FfiConverterOptionalTypeTrashItemId.read(buf),
                )
            3 -> TransferEntryOutcome.Skipped(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            else -> throw RuntimeException("invalid enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: TransferEntryOutcome): ULong = when(value) {
        is TransferEntryOutcome.Copied -> {

            (
                4UL
                + FfiConverterTypeCopyReport.allocationSize(value.`report`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedPolicy`)
                + FfiConverterOptionalTypeTrashItemId.allocationSize(value.`overwrittenTrashItemId`)
            )
        }
        is TransferEntryOutcome.Moved -> {

            (
                4UL
                + FfiConverterTypeMoveReport.allocationSize(value.`report`)
                + FfiConverterOptionalTypeConflictPolicy.allocationSize(value.`appliedPolicy`)
                + FfiConverterOptionalTypeTrashItemId.allocationSize(value.`overwrittenTrashItemId`)
            )
        }
        is TransferEntryOutcome.Skipped -> {

            (
                4UL
                + FfiConverterString.allocationSize(value.`sourceRelativePath`)
                + FfiConverterString.allocationSize(value.`destinationRelativePath`)
            )
        }
    }

    override fun write(value: TransferEntryOutcome, buf: ByteBuffer) {
        when(value) {
            is TransferEntryOutcome.Copied -> {
                buf.putInt(1)
                FfiConverterTypeCopyReport.write(value.`report`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedPolicy`, buf)
                FfiConverterOptionalTypeTrashItemId.write(value.`overwrittenTrashItemId`, buf)
                Unit
            }
            is TransferEntryOutcome.Moved -> {
                buf.putInt(2)
                FfiConverterTypeMoveReport.write(value.`report`, buf)
                FfiConverterOptionalTypeConflictPolicy.write(value.`appliedPolicy`, buf)
                FfiConverterOptionalTypeTrashItemId.write(value.`overwrittenTrashItemId`, buf)
                Unit
            }
            is TransferEntryOutcome.Skipped -> {
                buf.putInt(3)
                FfiConverterString.write(value.`sourceRelativePath`, buf)
                FfiConverterString.write(value.`destinationRelativePath`, buf)
                Unit
            }
        }.let {  }
    }
}

enum class TransportSecurityMode {

    TLS,
    HTTP_TRUSTED_NETWORK;

    companion object
}

public object FfiConverterTypeTransportSecurityMode: FfiConverterRustBuffer<TransportSecurityMode> {
    override fun read(buf: ByteBuffer) = try {
        TransportSecurityMode.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: TransportSecurityMode) = 4UL

    override fun write(value: TransportSecurityMode, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

enum class TrashReason {

    DELETED,
    OVERWRITTEN_BY_COPY,
    OVERWRITTEN_BY_MOVE,
    OVERWRITTEN_BY_RESTORE;

    companion object
}

public object FfiConverterTypeTrashReason: FfiConverterRustBuffer<TrashReason> {
    override fun read(buf: ByteBuffer) = try {
        TrashReason.values()[buf.getInt() - 1]
    } catch (e: IndexOutOfBoundsException) {
        throw RuntimeException("invalid enum value, something is very wrong!!", e)
    }

    override fun allocationSize(value: TrashReason) = 4UL

    override fun write(value: TrashReason, buf: ByteBuffer) {
        buf.putInt(value.ordinal + 1)
    }
}

sealed class ZeexException: kotlin.Exception() {

    class InvalidIdentifier(

        val `field`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "field=${ `field` }, reason=${ `reason` }"
    }

    class InvalidPath(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class NotFound(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class AlreadyExists(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class PermissionDenied(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class Conflict(

        val `path`: kotlin.String,

        val `policy`: ConflictPolicy
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, policy=${ `policy` }"
    }

    class UnsupportedAction(

        val `action`: ContextAction
        ) : ZeexException() {
        override val message
            get() = "action=${ `action` }"
    }

    class UnsupportedImageFormat(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class InvalidImageData(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class ImageMemoryLimitExceeded(

        val `path`: kotlin.String,

        val `requiredBytes`: kotlin.ULong,

        val `limitBytes`: kotlin.ULong
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, requiredBytes=${ `requiredBytes` }, limitBytes=${ `limitBytes` }"
    }

    class UnsupportedTextExtension(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class BinaryTextFile(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class InvalidTextEncoding(

        val `path`: kotlin.String,

        val `validUpTo`: kotlin.ULong
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, validUpTo=${ `validUpTo` }"
    }

    class InvalidTextWindow(

        val `path`: kotlin.String,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }, reason=${ `reason` }"
    }

    class ResourceLimitExceeded(

        val `resource`: kotlin.String,

        val `limitBytes`: kotlin.ULong,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "resource=${ `resource` }, limitBytes=${ `limitBytes` }, reason=${ `reason` }"
    }

    class TransportSecurityViolation(

        val `mode`: TransportSecurityMode,

        val `reason`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "mode=${ `mode` }, reason=${ `reason` }"
    }

    class StaleDirectory(

        val `path`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "path=${ `path` }"
    }

    class InvalidDirectoryRange(

        val `offset`: kotlin.UInt,

        val `limit`: kotlin.UInt
        ) : ZeexException() {
        override val message
            get() = "offset=${ `offset` }, limit=${ `limit` }"
    }

    class Internal(

        val `detail`: kotlin.String
        ) : ZeexException() {
        override val message
            get() = "detail=${ `detail` }"
    }

    companion object ErrorHandler : UniffiRustCallStatusErrorHandler<ZeexException> {
        override fun lift(error_buf: RustBuffer.ByValue): ZeexException = FfiConverterTypeZeexError.lift(error_buf)
    }

}

public object FfiConverterTypeZeexError : FfiConverterRustBuffer<ZeexException> {
    override fun read(buf: ByteBuffer): ZeexException {

        return when(buf.getInt()) {
            1 -> ZeexException.InvalidIdentifier(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            2 -> ZeexException.InvalidPath(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            3 -> ZeexException.NotFound(
                FfiConverterString.read(buf),
                )
            4 -> ZeexException.AlreadyExists(
                FfiConverterString.read(buf),
                )
            5 -> ZeexException.PermissionDenied(
                FfiConverterString.read(buf),
                )
            6 -> ZeexException.Conflict(
                FfiConverterString.read(buf),
                FfiConverterTypeConflictPolicy.read(buf),
                )
            7 -> ZeexException.UnsupportedAction(
                FfiConverterTypeContextAction.read(buf),
                )
            8 -> ZeexException.UnsupportedImageFormat(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            9 -> ZeexException.InvalidImageData(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            10 -> ZeexException.ImageMemoryLimitExceeded(
                FfiConverterString.read(buf),
                FfiConverterULong.read(buf),
                FfiConverterULong.read(buf),
                )
            11 -> ZeexException.UnsupportedTextExtension(
                FfiConverterString.read(buf),
                )
            12 -> ZeexException.BinaryTextFile(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            13 -> ZeexException.InvalidTextEncoding(
                FfiConverterString.read(buf),
                FfiConverterULong.read(buf),
                )
            14 -> ZeexException.InvalidTextWindow(
                FfiConverterString.read(buf),
                FfiConverterString.read(buf),
                )
            15 -> ZeexException.ResourceLimitExceeded(
                FfiConverterString.read(buf),
                FfiConverterULong.read(buf),
                FfiConverterString.read(buf),
                )
            16 -> ZeexException.TransportSecurityViolation(
                FfiConverterTypeTransportSecurityMode.read(buf),
                FfiConverterString.read(buf),
                )
            17 -> ZeexException.StaleDirectory(
                FfiConverterString.read(buf),
                )
            18 -> ZeexException.InvalidDirectoryRange(
                FfiConverterUInt.read(buf),
                FfiConverterUInt.read(buf),
                )
            19 -> ZeexException.Internal(
                FfiConverterString.read(buf),
                )
            else -> throw RuntimeException("invalid error enum value, something is very wrong!!")
        }
    }

    override fun allocationSize(value: ZeexException): ULong {
        return when(value) {
            is ZeexException.InvalidIdentifier -> (

                4UL
                + FfiConverterString.allocationSize(value.`field`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.InvalidPath -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.NotFound -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.AlreadyExists -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.PermissionDenied -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.Conflict -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterTypeConflictPolicy.allocationSize(value.`policy`)
            )
            is ZeexException.UnsupportedAction -> (

                4UL
                + FfiConverterTypeContextAction.allocationSize(value.`action`)
            )
            is ZeexException.UnsupportedImageFormat -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.InvalidImageData -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.ImageMemoryLimitExceeded -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterULong.allocationSize(value.`requiredBytes`)
                + FfiConverterULong.allocationSize(value.`limitBytes`)
            )
            is ZeexException.UnsupportedTextExtension -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.BinaryTextFile -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.InvalidTextEncoding -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterULong.allocationSize(value.`validUpTo`)
            )
            is ZeexException.InvalidTextWindow -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.ResourceLimitExceeded -> (

                4UL
                + FfiConverterString.allocationSize(value.`resource`)
                + FfiConverterULong.allocationSize(value.`limitBytes`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.TransportSecurityViolation -> (

                4UL
                + FfiConverterTypeTransportSecurityMode.allocationSize(value.`mode`)
                + FfiConverterString.allocationSize(value.`reason`)
            )
            is ZeexException.StaleDirectory -> (

                4UL
                + FfiConverterString.allocationSize(value.`path`)
            )
            is ZeexException.InvalidDirectoryRange -> (

                4UL
                + FfiConverterUInt.allocationSize(value.`offset`)
                + FfiConverterUInt.allocationSize(value.`limit`)
            )
            is ZeexException.Internal -> (

                4UL
                + FfiConverterString.allocationSize(value.`detail`)
            )
        }
    }

    override fun write(value: ZeexException, buf: ByteBuffer) {
        when(value) {
            is ZeexException.InvalidIdentifier -> {
                buf.putInt(1)
                FfiConverterString.write(value.`field`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.InvalidPath -> {
                buf.putInt(2)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.NotFound -> {
                buf.putInt(3)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.AlreadyExists -> {
                buf.putInt(4)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.PermissionDenied -> {
                buf.putInt(5)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.Conflict -> {
                buf.putInt(6)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterTypeConflictPolicy.write(value.`policy`, buf)
                Unit
            }
            is ZeexException.UnsupportedAction -> {
                buf.putInt(7)
                FfiConverterTypeContextAction.write(value.`action`, buf)
                Unit
            }
            is ZeexException.UnsupportedImageFormat -> {
                buf.putInt(8)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.InvalidImageData -> {
                buf.putInt(9)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.ImageMemoryLimitExceeded -> {
                buf.putInt(10)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterULong.write(value.`requiredBytes`, buf)
                FfiConverterULong.write(value.`limitBytes`, buf)
                Unit
            }
            is ZeexException.UnsupportedTextExtension -> {
                buf.putInt(11)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.BinaryTextFile -> {
                buf.putInt(12)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.InvalidTextEncoding -> {
                buf.putInt(13)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterULong.write(value.`validUpTo`, buf)
                Unit
            }
            is ZeexException.InvalidTextWindow -> {
                buf.putInt(14)
                FfiConverterString.write(value.`path`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.ResourceLimitExceeded -> {
                buf.putInt(15)
                FfiConverterString.write(value.`resource`, buf)
                FfiConverterULong.write(value.`limitBytes`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.TransportSecurityViolation -> {
                buf.putInt(16)
                FfiConverterTypeTransportSecurityMode.write(value.`mode`, buf)
                FfiConverterString.write(value.`reason`, buf)
                Unit
            }
            is ZeexException.StaleDirectory -> {
                buf.putInt(17)
                FfiConverterString.write(value.`path`, buf)
                Unit
            }
            is ZeexException.InvalidDirectoryRange -> {
                buf.putInt(18)
                FfiConverterUInt.write(value.`offset`, buf)
                FfiConverterUInt.write(value.`limit`, buf)
                Unit
            }
            is ZeexException.Internal -> {
                buf.putInt(19)
                FfiConverterString.write(value.`detail`, buf)
                Unit
            }
        }.let {  }
    }

}

public object FfiConverterOptionalUInt: FfiConverterRustBuffer<kotlin.UInt?> {
    override fun read(buf: ByteBuffer): kotlin.UInt? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterUInt.read(buf)
    }

    override fun allocationSize(value: kotlin.UInt?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterUInt.allocationSize(value)
        }
    }

    override fun write(value: kotlin.UInt?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterUInt.write(value, buf)
        }
    }
}

public object FfiConverterOptionalULong: FfiConverterRustBuffer<kotlin.ULong?> {
    override fun read(buf: ByteBuffer): kotlin.ULong? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterULong.read(buf)
    }

    override fun allocationSize(value: kotlin.ULong?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterULong.allocationSize(value)
        }
    }

    override fun write(value: kotlin.ULong?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterULong.write(value, buf)
        }
    }
}

public object FfiConverterOptionalString: FfiConverterRustBuffer<kotlin.String?> {
    override fun read(buf: ByteBuffer): kotlin.String? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterString.read(buf)
    }

    override fun allocationSize(value: kotlin.String?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterString.allocationSize(value)
        }
    }

    override fun write(value: kotlin.String?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterString.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeConflictResolution: FfiConverterRustBuffer<ConflictResolution?> {
    override fun read(buf: ByteBuffer): ConflictResolution? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeConflictResolution.read(buf)
    }

    override fun allocationSize(value: ConflictResolution?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeConflictResolution.allocationSize(value)
        }
    }

    override fun write(value: ConflictResolution?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeConflictResolution.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeSessionClipboard: FfiConverterRustBuffer<SessionClipboard?> {
    override fun read(buf: ByteBuffer): SessionClipboard? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeSessionClipboard.read(buf)
    }

    override fun allocationSize(value: SessionClipboard?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeSessionClipboard.allocationSize(value)
        }
    }

    override fun write(value: SessionClipboard?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeSessionClipboard.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeConflictPolicy: FfiConverterRustBuffer<ConflictPolicy?> {
    override fun read(buf: ByteBuffer): ConflictPolicy? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeConflictPolicy.read(buf)
    }

    override fun allocationSize(value: ConflictPolicy?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeConflictPolicy.allocationSize(value)
        }
    }

    override fun write(value: ConflictPolicy?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeConflictPolicy.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeJpegRotationMode: FfiConverterRustBuffer<JpegRotationMode?> {
    override fun read(buf: ByteBuffer): JpegRotationMode? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeJpegRotationMode.read(buf)
    }

    override fun allocationSize(value: JpegRotationMode?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeJpegRotationMode.allocationSize(value)
        }
    }

    override fun write(value: JpegRotationMode?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeJpegRotationMode.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeSessionId: FfiConverterRustBuffer<SessionId?> {
    override fun read(buf: ByteBuffer): SessionId? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeSessionId.read(buf)
    }

    override fun allocationSize(value: SessionId?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeSessionId.allocationSize(value)
        }
    }

    override fun write(value: SessionId?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeSessionId.write(value, buf)
        }
    }
}

public object FfiConverterOptionalTypeTrashItemId: FfiConverterRustBuffer<TrashItemId?> {
    override fun read(buf: ByteBuffer): TrashItemId? {
        if (buf.get().toInt() == 0) {
            return null
        }
        return FfiConverterTypeTrashItemId.read(buf)
    }

    override fun allocationSize(value: TrashItemId?): ULong {
        if (value == null) {
            return 1UL
        } else {
            return 1UL + FfiConverterTypeTrashItemId.allocationSize(value)
        }
    }

    override fun write(value: TrashItemId?, buf: ByteBuffer) {
        if (value == null) {
            buf.put(0)
        } else {
            buf.put(1)
            FfiConverterTypeTrashItemId.write(value, buf)
        }
    }
}

public object FfiConverterSequenceString: FfiConverterRustBuffer<List<kotlin.String>> {
    override fun read(buf: ByteBuffer): List<kotlin.String> {
        val len = buf.getInt()
        return List<kotlin.String>(len) {
            FfiConverterString.read(buf)
        }
    }

    override fun allocationSize(value: List<kotlin.String>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterString.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<kotlin.String>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterString.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeBreadcrumbSegment: FfiConverterRustBuffer<List<BreadcrumbSegment>> {
    override fun read(buf: ByteBuffer): List<BreadcrumbSegment> {
        val len = buf.getInt()
        return List<BreadcrumbSegment>(len) {
            FfiConverterTypeBreadcrumbSegment.read(buf)
        }
    }

    override fun allocationSize(value: List<BreadcrumbSegment>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeBreadcrumbSegment.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<BreadcrumbSegment>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeBreadcrumbSegment.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeClosedTabRecord: FfiConverterRustBuffer<List<ClosedTabRecord>> {
    override fun read(buf: ByteBuffer): List<ClosedTabRecord> {
        val len = buf.getInt()
        return List<ClosedTabRecord>(len) {
            FfiConverterTypeClosedTabRecord.read(buf)
        }
    }

    override fun allocationSize(value: List<ClosedTabRecord>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeClosedTabRecord.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<ClosedTabRecord>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeClosedTabRecord.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypePcSessionInfo: FfiConverterRustBuffer<List<PcSessionInfo>> {
    override fun read(buf: ByteBuffer): List<PcSessionInfo> {
        val len = buf.getInt()
        return List<PcSessionInfo>(len) {
            FfiConverterTypePcSessionInfo.read(buf)
        }
    }

    override fun allocationSize(value: List<PcSessionInfo>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypePcSessionInfo.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<PcSessionInfo>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypePcSessionInfo.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeStorageEntryMetadata: FfiConverterRustBuffer<List<StorageEntryMetadata>> {
    override fun read(buf: ByteBuffer): List<StorageEntryMetadata> {
        val len = buf.getInt()
        return List<StorageEntryMetadata>(len) {
            FfiConverterTypeStorageEntryMetadata.read(buf)
        }
    }

    override fun allocationSize(value: List<StorageEntryMetadata>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeStorageEntryMetadata.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<StorageEntryMetadata>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeStorageEntryMetadata.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeTabSnapshot: FfiConverterRustBuffer<List<TabSnapshot>> {
    override fun read(buf: ByteBuffer): List<TabSnapshot> {
        val len = buf.getInt()
        return List<TabSnapshot>(len) {
            FfiConverterTypeTabSnapshot.read(buf)
        }
    }

    override fun allocationSize(value: List<TabSnapshot>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeTabSnapshot.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<TabSnapshot>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeTabSnapshot.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeTrashItemMetadata: FfiConverterRustBuffer<List<TrashItemMetadata>> {
    override fun read(buf: ByteBuffer): List<TrashItemMetadata> {
        val len = buf.getInt()
        return List<TrashItemMetadata>(len) {
            FfiConverterTypeTrashItemMetadata.read(buf)
        }
    }

    override fun allocationSize(value: List<TrashItemMetadata>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeTrashItemMetadata.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<TrashItemMetadata>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeTrashItemMetadata.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeFolderContextAction: FfiConverterRustBuffer<List<FolderContextAction>> {
    override fun read(buf: ByteBuffer): List<FolderContextAction> {
        val len = buf.getInt()
        return List<FolderContextAction>(len) {
            FfiConverterTypeFolderContextAction.read(buf)
        }
    }

    override fun allocationSize(value: List<FolderContextAction>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeFolderContextAction.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<FolderContextAction>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeFolderContextAction.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeRestoreEntryOutcome: FfiConverterRustBuffer<List<RestoreEntryOutcome>> {
    override fun read(buf: ByteBuffer): List<RestoreEntryOutcome> {
        val len = buf.getInt()
        return List<RestoreEntryOutcome>(len) {
            FfiConverterTypeRestoreEntryOutcome.read(buf)
        }
    }

    override fun allocationSize(value: List<RestoreEntryOutcome>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeRestoreEntryOutcome.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<RestoreEntryOutcome>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeRestoreEntryOutcome.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeSelectionContextAction: FfiConverterRustBuffer<List<SelectionContextAction>> {
    override fun read(buf: ByteBuffer): List<SelectionContextAction> {
        val len = buf.getInt()
        return List<SelectionContextAction>(len) {
            FfiConverterTypeSelectionContextAction.read(buf)
        }
    }

    override fun allocationSize(value: List<SelectionContextAction>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeSelectionContextAction.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<SelectionContextAction>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeSelectionContextAction.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeSessionEvent: FfiConverterRustBuffer<List<SessionEvent>> {
    override fun read(buf: ByteBuffer): List<SessionEvent> {
        val len = buf.getInt()
        return List<SessionEvent>(len) {
            FfiConverterTypeSessionEvent.read(buf)
        }
    }

    override fun allocationSize(value: List<SessionEvent>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeSessionEvent.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<SessionEvent>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeSessionEvent.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeTransferEntryOutcome: FfiConverterRustBuffer<List<TransferEntryOutcome>> {
    override fun read(buf: ByteBuffer): List<TransferEntryOutcome> {
        val len = buf.getInt()
        return List<TransferEntryOutcome>(len) {
            FfiConverterTypeTransferEntryOutcome.read(buf)
        }
    }

    override fun allocationSize(value: List<TransferEntryOutcome>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeTransferEntryOutcome.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<TransferEntryOutcome>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeTransferEntryOutcome.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeSessionId: FfiConverterRustBuffer<List<SessionId>> {
    override fun read(buf: ByteBuffer): List<SessionId> {
        val len = buf.getInt()
        return List<SessionId>(len) {
            FfiConverterTypeSessionId.read(buf)
        }
    }

    override fun allocationSize(value: List<SessionId>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeSessionId.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<SessionId>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeSessionId.write(it, buf)
        }
    }
}

public object FfiConverterSequenceTypeTrashItemId: FfiConverterRustBuffer<List<TrashItemId>> {
    override fun read(buf: ByteBuffer): List<TrashItemId> {
        val len = buf.getInt()
        return List<TrashItemId>(len) {
            FfiConverterTypeTrashItemId.read(buf)
        }
    }

    override fun allocationSize(value: List<TrashItemId>): ULong {
        val sizeForLength = 4UL
        val sizeForItems = value.map { FfiConverterTypeTrashItemId.allocationSize(it) }.sum()
        return sizeForLength + sizeForItems
    }

    override fun write(value: List<TrashItemId>, buf: ByteBuffer) {
        buf.putInt(value.size)
        value.iterator().forEach {
            FfiConverterTypeTrashItemId.write(it, buf)
        }
    }
}

public typealias SessionId = kotlin.String
public typealias FfiConverterTypeSessionId = FfiConverterString

public typealias TabId = kotlin.String
public typealias FfiConverterTypeTabId = FfiConverterString

public typealias TrashItemId = kotlin.String
public typealias FfiConverterTypeTrashItemId = FfiConverterString
