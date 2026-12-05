package android.os;

/** Compile-only stub; the device's own class is used at run time. Never in the dex. */
public class Binder implements IBinder {
    public void attachInterface(IInterface owner, String descriptor) {
        throw new UnsupportedOperationException("stub");
    }

    protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
        throw new UnsupportedOperationException("stub");
    }
}
