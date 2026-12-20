import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import java.util.Arrays;

public final class AvcInfo {
    private static final int[][] MODES = {
        {1024, 768}, {1280, 960}, {1536, 1152}, {2048, 1536}
    };

    public static void main(String[] args) throws Exception {
        String mime = MediaFormat.MIMETYPE_VIDEO_AVC;
        System.out.println("sdk=" + android.os.Build.VERSION.SDK_INT +
                           " uid=" + android.os.Process.myUid());
        MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
        for (MediaCodecInfo info : list.getCodecInfos()) {
            if (!info.isEncoder() || info.isAlias() || !Arrays.asList(info.getSupportedTypes()).contains(mime)) {
                continue;
            }
            MediaCodecInfo.CodecCapabilities caps = info.getCapabilitiesForType(mime);
            MediaCodecInfo.VideoCapabilities video = caps.getVideoCapabilities();
            System.out.println(info.getName() + " hw=" + info.isHardwareAccelerated()
                    + " sw=" + info.isSoftwareOnly() + " vendor=" + info.isVendor()
                    + " formats=" + Arrays.toString(caps.colorFormats));
            for (int[] mode : MODES) {
                System.out.println("  " + mode[0] + "x" + mode[1]
                    + " advertised 30=" + video.areSizeAndRateSupported(mode[0],mode[1],30)
                    + " 60=" + video.areSizeAndRateSupported(mode[0],mode[1],60));
            }
            System.out.println("  perf=" + video.getSupportedPerformancePoints());
            for (MediaCodecInfo.CodecProfileLevel pair : caps.profileLevels) {
                System.out.printf("  profile=%x maxLevel=%x%n",pair.profile,pair.level);
            }
        }
        MediaCodec selected = MediaCodec.createEncoderByType(mime);
        try {
            System.out.println("default=" + selected.getName()
                    + " hw=" + selected.getCodecInfo().isHardwareAccelerated());
        } finally {
            selected.release();
        }
    }
}
